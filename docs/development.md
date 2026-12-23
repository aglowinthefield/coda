# Development

You need the services in [Requirements](../README.md#requirements) and a `.env` file as in the [quick start](../README.md#quick-start). To skip the login screen on a trusted network, add `CODA_NO_AUTH=1`. Never point a development checkout at your real importer.

## Set up

Install the tools once:

```sh
cargo install --locked watchexec-cli sccache cargo-nextest
```

To share compiled dependencies between worktrees, add this to `~/.cargo/config.toml`:

```toml
[build]
rustc-wrapper = "sccache"
```

## Run with hot reload

Run these in two terminals, from the checkout or worktree you want to watch:

```sh
npm run server   # coda-server on 127.0.0.1:8770, rebuilt and restarted on Rust and SQL changes
npm run ui       # Vite on 127.0.0.1:5180 with hot reload, /api proxied to port 8770
```

`npm run server` builds `ui/dist` first if it is missing, because the server embeds that folder at compile time. In a worktree, it also copies the main checkout's `coda.db` on the first run, so an unmerged migration never touches the real one. The copy needs the `sqlite3` command.

If the development machine has no browser, you can publish both ports on a tailnet. The settings persist:

```sh
tailscale serve --bg --https 5173 http://127.0.0.1:5180   # development UI
tailscale serve --bg --https 8770 http://127.0.0.1:8770   # coda-server with the built UI
```

Then open `https://<host>.<tailnet>.ts.net:5173`.

## Test

`npm test` runs the suite with nextest, then the documentation tests.

The live tests, `crates/*/tests/real_*.rs`, query a real MusicBrainz mirror and a real beets library, and fail when either is unreachable. Some of them expect the author's library. To skip them, set `CODA_SKIP_LIVE=1`, as CI does.

CI also runs these checks:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
npm --prefix ui run lint
```

After you change the HTTP API, regenerate the spec and the UI's types:

```sh
cargo run -p coda-server -- --dump-openapi > ui/openapi.json
npm --prefix ui run generate
```

[`AGENTS.md`](../AGENTS.md) has the rules for code layout, migrations, and decision records.
