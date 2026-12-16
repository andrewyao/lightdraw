/// Best-effort usage beacon to the site's counter. Failures are ignored.
pub fn track(name: &'static str) {
    if let Some(w) = web_sys::window() {
        let body = format!(r#"{{"app":"draw","name":"{name}"}}"#);
        let _ = w.navigator().send_beacon_with_opt_str("/api/e", Some(&body));
    }
}
