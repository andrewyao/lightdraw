# client

The browser app: Leptos chrome around the engine's canvas. Each document is a `doc::Replica`, settled by a room hosted in the tab for a browser document or by the server over `/ws/{room}` for a server document.

## Run locally

Build the client, then serve it from the room server. Run both from the repository root.

```sh
(cd crates/client && trunk build --release)
cargo run -p server
```

The server listens on :8080 and serves `crates/client/dist`. Open http://localhost:8080/ for the document list: create a document, import a file, or open a document this browser has opened before. The list (ids, local names, last opened) lives in this browser's localStorage. The URL hash is the document id (`[a-z0-9-]`). In a document, click its name to rename it. Documents goes back to the list, and New creates another document.

## Document types

Every document is 2D or 3D, and creating one asks which.

- A **2D** document is one flat canvas, seen from the top. It has no spheres, push/pull, elevation, floors, look lab, or components with depth.
- A **3D** document opens in Quad: Top and 3D above, Front and Right below.

Convert to 3D turns a 2D document into a 3D one for everyone in it. Nothing turns a 3D document into a 2D one, and undo does not reverse a conversion. A document made before types existed gets one when it is next opened: 3D if anything in it has depth or height, otherwise 2D. The type is stored in the document, as `Intrinsic::Dimension` on its page.

## Storage

Documents are local-first. A new document is kept in this browser's IndexedDB: it opens, edits, and saves with no server connection. Nothing leaves the browser until you click Invite. Invite starts a session on the server from your copy, copies the page's link to the clipboard, and shows "shared · online". Anyone who opens the link joins the session as a guest and edits live with you. Your browser keeps saving its copy while you share; Stop inviting leaves the session and keeps editing the copy alone.

Guests keep nothing: a guest's browser never writes IndexedDB. The server holds a document only while its session is live, in memory. When the last person leaves, the session lasts 60 s more (`LIGHTDRAW_GRACE_MS`) so a reload can rejoin, then the server drops it. A guest who opens the link after that sees "This session has ended". Anyone holding a copy can click Invite again to start a new session with their latest content.

Documents created before this, which the server stored, stay reachable: the server reads the room it saved, and never writes it. A browser that listed such a document joins its session and starts keeping a copy, so the document moves into the browsers that listed it.

### Files

Export downloads the open document as `<name>.lightdraw`. Import, on the document list, opens such a file as a new document and never changes an existing one. The file holds the document's current content without deleted shapes. A file made by a newer version of the app is refused.

Clearing the browser's site data deletes its documents. An exported file is the only backup.

## Controls

- In a 3D document, each pane's corner button enlarges it to fill the canvas and shrinks it back. Q does the same for the active pane. The flat panes share one target and zoom, so panning Front sideways pans Top too; the 3D pane orbits on its own. Selection, hover, drafts, and peers show in every pane.
- In a 3D document, 1/2/3/4/5 turn the 3D pane to Front/Right/Top/Back/Left.
- In a flat view, a press on a face that looks at you draws on that face, and a press on empty space draws on the plane through the origin that faces you (Front: y = 0). Drag moves in the view plane.
- Tools: V select, R rectangle, D diamond, O ellipse, H hexagon, Y triangle, S sphere, A arrow, L line, T text, N note, U push/pull, E eraser. The shape tools sit in the icon palette on the left edge; every tool button shows its key.
- In the 3D pane, draw on the ground, or press on a face to draw on that face.
- After a shape, connector, text, or note is made, the tool goes back to Select.
- Selecting a shape opens the Style panel: text and border colours from one palette, background colour from a lighter one, border thickness (0 hides the border), and background opacity. Each change applies to every selected shape as one undo step. In a flat view an opaque background hides what is under it; in the 3D pane colours join the hologram's hue family.
- In a flat view, a single selected shape shows a handle on each corner of its outline: drag one to resize in the view plane, with the opposite corner fixed.
- Select tool: drag moves on the work plane; Shift-drag in the 3D pane moves out along the face you press, so the top face lifts and a side face slides sideways; the axis arrows move along one axis; Shift-click toggles selection.
- Elevation, in a 3D document: the panel's Elevation box sets the selection's height above the ground in cells, and ] raises it or [ lowers it by one. Lowering stops at the ground. Each change is one undo step.
- Right-drag orbits (pans in a flat view), middle-drag or Space-drag pans, the wheel dollies to the cursor. Each acts on the pane under the pointer.
- Double-click a face or connector to type. Enter or Escape commits.
- The eraser (E) deletes what you press or drag across; red marks what it would take, and one drag is one undo step. It stays on until you pick another tool or press Escape. Delete or Backspace deletes the selection. Cmd/Ctrl+Z undoes, Shift+Cmd/Ctrl+Z redoes.
- In a 3D document, F toggles prototype B (stacked floors), PageUp/PageDown change floor.
- K opens the component library, G the look lab (3D documents only).

### Touch

- One finger uses the current tool, as the primary mouse button does. Double-tap to type.
- Two fingers pinch to zoom, and drag to pan a flat pane or orbit the 3D one. Three fingers pan any pane.
- A Delete button shows while something is selected.
- There is no touch equivalent for Shift-click or for dragging a component out of the library; tap a component to place it.

On a narrow screen the document's bar moves to the top, with New, Invite, Export, and Convert to 3D behind its menu button. The tools become one scrolling row below the canvas, and panels open as sheets above it.

## Debug hook

`window.__lightdraw.occurrences()`, `.camera()` (the active pane's, including `dimension`, `orthographic`, `layout`, and `sight`), `.panes()` (each pane's `sight` and `rect`), `.dimension()` (the document's type), `.peers()`, and `.me()` return plain objects for automated checks.
