# cloudflare

The Cloudflare port of `crates/server`: a Worker routed at
`andrewyao.app/draw/ws/*`, with one Durable Object per room. The client is
served as static files by the andrewyao.app site.

Documents are local-first: each lives in the IndexedDB of the browsers that
hold a copy, and reaches a room only when its holder clicks Share. The Share
seeds the room. Guests who open the link join that session and keep nothing.
The object holds the document in memory only while the session is live. When
the last socket leaves, an alarm ends the session 60 s later unless someone
joined meanwhile; if the runtime evicts the object sooner, the session ends
sooner. A guest who arrives after that is told the session ended, and the
holder can Share again.

Rooms that earlier versions stored in the object's SQLite stay reachable: a
guest arriving with no session live restores from those tables, which are
read and never written. The browsers that listed those documents start
keeping copies when they next open them.

`scripts/deploy-web.sh` builds the client into that site's `public/draw` and
deploys this Worker. `wrangler dev` here runs it locally.
