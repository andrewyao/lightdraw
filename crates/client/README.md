# client

The browser app: Leptos chrome around the engine's canvas. Each document is a `doc::Replica`, settled by a room hosted in the tab for a browser document or by the server over `/ws/{room}` for a server document.

## Run locally

Build the client, then serve it from the room server. Run both from the repository root.

```sh
(cd crates/client && trunk build --release)
cargo run -p server
```

The server listens on :8080 and serves `crates/client/dist`. Open http://localhost:8080/. A first visit opens a new document named Untitled; click its name, bottom left, to rename it. Later visits show the document list: start a new document, or open one this browser has opened before. The list (ids, local names, last opened) lives in this browser's localStorage. The URL hash is the document id (`[a-z0-9-]`). Bottom left, Documents goes back to the list and New starts another Untitled document.

Documents are local-first. A new document is kept in this browser's IndexedDB: it opens, edits, and saves with no server connection. Nothing leaves the browser until you click Share. Share starts a session on the server from your copy, copies the page's link to the clipboard, and shows "shared · online". Anyone who opens the link joins the session as a guest and edits live with you. Your browser keeps saving its copy while you share; Stop sharing leaves the session and keeps editing the copy alone.

Guests keep nothing: a guest's browser never writes IndexedDB. The server holds a document only while its session is live, in memory. When the last person leaves, the session lasts 60 s more (`LIGHTDRAW_GRACE_MS`) so a reload can rejoin, then the server drops it. A guest who opens the link after that sees "This session has ended". Anyone holding a copy can click Share again to start a new session with their latest content.

Documents created before this, which the server stored, stay reachable: the server reads the room it saved, and never writes it. A browser that listed such a document joins its session and starts keeping a copy, so the document moves into the browsers that listed it.

## Controls

- The toolbar's 3D | 2D [view] | Quad control picks the layout. 2D, the default, is one flat view with no glow or screen effects, looking from the Top, Front, Right, Back, or Left: right-drag pans, and push/pull, orbit, and Shift-drag's move out of a face are off (the Elevation box and [ ] still lift shapes). 3D is the hologram with orbit, push/pull, and every camera angle. Quad shows four panes in third-angle order: Top and 3D above, Front and Right below. The flat panes share one target and zoom, so panning Front sideways pans Top too; the 3D pane orbits on its own. Selection, hover, drafts, and peers show in every pane.
- M switches between 3D and 2D (2D comes back to its last view). Q switches Quad on and back to the layout before it. 1/2/3/4/5 are Front/Right/Top/Back/Left: in 2D they pick the view, and in a 3D pane (the 3D layout, or Quad's 3D pane under the pointer) they snap the camera.
- In a flat view, a press on a face that looks at you draws on that face, and a press on empty space draws on the plane through the origin that faces you (Front: y = 0). Drag moves in the view plane.
- Tools: V select, R rectangle, D diamond, O ellipse, H hexagon, Y triangle, S sphere, A arrow, L line, T text, N note, U push/pull, E eraser. The shape tools sit in the icon palette on the left edge; every tool button shows its key.
- In 3D, draw on the ground, or press on a face to draw on that face.
- After a shape, connector, text, or note is made, the tool goes back to Select.
- Selecting a shape opens the Style panel: text and border colours from one palette, background colour from a lighter one, border thickness (0 hides the border), and background opacity. Each change applies to every selected shape as one undo step. In 2D an opaque background hides what is under it; in 3D colours join the hologram's hue family.
- In a flat view, a single selected shape shows a handle on each corner of its outline: drag one to resize in the view plane, with the opposite corner fixed.
- Select tool: drag moves on the work plane; Shift-drag (3D) moves out along the face you press, so the top face lifts and a side face slides sideways; the axis arrows move along one axis; Shift-click toggles selection.
- Elevation, in 2D and 3D: the panel's Elevation box sets the selection's height above the ground in cells, and ] raises it or [ lowers it by one. Lowering stops at the ground. Each change is one undo step.
- Right-drag orbits (pans in a flat view), middle-drag or Space-drag pans, the wheel dollies to the cursor. Each acts on the pane under the pointer.
- Double-click a face or connector to type. Enter or Escape commits.
- The eraser (E) deletes what you press or drag across; red marks what it would take, and one drag is one undo step. It stays on until you pick another tool or press Escape. Delete or Backspace deletes the selection. Cmd/Ctrl+Z undoes, Shift+Cmd/Ctrl+Z redoes.
- F toggles prototype B (stacked floors), PageUp/PageDown change floor.
- K opens the component library, G the look lab.

## Debug hook

`window.__lightdraw.occurrences()`, `.camera()` (the active pane's, including `dimension`, `orthographic`, `layout`, and `sight`), `.panes()` (each pane's `sight` and `rect`), `.peers()`, and `.me()` return plain objects for automated checks.
