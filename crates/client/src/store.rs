//! Browser documents' snapshots in IndexedDB: database "lightdraw", object
//! store "documents", key the document id, value the snapshot bytes.

use js_sys::{Promise, Uint8Array};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{IdbDatabase, IdbOpenDbRequest, IdbRequest, IdbTransaction, IdbTransactionMode};

const DATABASE: &str = "lightdraw";
const DOCUMENTS: &str = "documents";

#[derive(Debug)]
pub struct Store {
    db: IdbDatabase,
}

impl Store {
    pub async fn open() -> Result<Store, JsValue> {
        let factory = web_sys::window()
            .ok_or(JsValue::NULL)?
            .indexed_db()?
            .ok_or(JsValue::NULL)?;
        let req: IdbOpenDbRequest = factory.open_with_u32(DATABASE, 1)?;
        let upgrade = Closure::once_into_js({
            let req = req.clone();
            move || {
                if let Ok(db) = req.result().and_then(|db| db.dyn_into::<IdbDatabase>()) {
                    let _ = db.create_object_store(DOCUMENTS);
                }
            }
        });
        req.set_onupgradeneeded(Some(upgrade.unchecked_ref()));
        settled(&req).await?;
        Ok(Store {
            db: req.result()?.dyn_into()?,
        })
    }

    /// The snapshot saved under `id`, or None if there is none.
    pub async fn get(&self, id: &str) -> Result<Option<Vec<u8>>, JsValue> {
        let req = self
            .db
            .transaction_with_str(DOCUMENTS)?
            .object_store(DOCUMENTS)?
            .get(&JsValue::from_str(id))?;
        settled(&req).await?;
        let value = req.result()?;
        if value.is_undefined() {
            return Ok(None);
        }
        Ok(Some(value.dyn_into::<Uint8Array>()?.to_vec()))
    }

    /// Starts the write before returning, so a write begun as the page hides
    /// is already queued. The future resolves once it is durable.
    pub fn put(&self, id: &str, bytes: &[u8]) -> Result<JsFuture, JsValue> {
        let tx = self
            .db
            .transaction_with_str_and_mode(DOCUMENTS, IdbTransactionMode::Readwrite)?;
        tx.object_store(DOCUMENTS)?
            .put_with_key(&Uint8Array::from(bytes), &JsValue::from_str(id))?;
        // A transaction left to auto-commit is aborted if the page unloads
        // first; an explicit commit survives a reload.
        #[allow(
            deprecated,
            reason = "web-sys flags commit(); it is standard IndexedDB 3"
        )]
        let _ = tx.commit();
        Ok(committed(&tx))
    }
}

fn settled(req: &IdbRequest) -> JsFuture {
    JsFuture::from(Promise::new(&mut |resolve, reject| {
        req.set_onsuccess(Some(&resolve));
        req.set_onerror(Some(&reject));
    }))
}

fn committed(tx: &IdbTransaction) -> JsFuture {
    JsFuture::from(Promise::new(&mut |resolve, reject| {
        tx.set_oncomplete(Some(&resolve));
        tx.set_onerror(Some(&reject));
        tx.set_onabort(Some(&reject));
    }))
}
