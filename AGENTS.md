# Repository Guidelines

## Project Overview

A JavaScript FluxDown plugin (`telegram-media`, version `1.0.1`, UI name **Telegram 媒体下载器**) adds download controls to Telegram Web (WebA/WebK, stories, pinned media, 5 UI languages). FluxDown downloads direct media URLs itself. For virtual, blob, restricted or page-only media, an independently authorized desktop Telegram client (`native/telegram-core`, `.exe` on Windows) streams media to a loopback HTTP relay that FluxDown reads with HTTP range requests.

Derived from Nestor Qin's Telegram Media Downloader 2.0; preserve attribution headers and GPL-3.0 `LICENSE`. `README.md` is the user-facing overview (purpose, install/login/proxy usage, architecture diagram); keep it in sync when behavior or architecture changes. This file is the engineering/AI-assistant guide.

## Architecture & Data Flow

1. **Page layer.** `page/pinned.js` runs in Telegram's main world and answers bounded DOM events (`fluxdown-telegram:read-viewer`, `fluxdown-telegram:read-pinned`) with stable media identifiers. Isolated `page/locator.js` and `page/telegram.js` read viewer, story, pinned and chat media on trusted clicks; only `{peer, messageId, mediaId, kind, story}` locators cross the page bridge—never virtual URLs. Keep media IDs as decimal strings.
2. **Plugin coordinator (`main.js`).** Page RPCs validate `ctx.caller === "page"`, Telegram origin and media inputs. Desktop RPCs require `caller === "desktop"`; receiver-bound commands also require a matching port and active lease (1 s heartbeat, 15 s expiry). The coordinator journals unfinished non-link jobs to `active-jobs` in `flux.storage`. Restored jobs survive startup without a lease. Before redispatching a restored job, reconcile its previous task ID: retain completed records, wait for active tasks, and remove only stale marked relay tasks with `deleteFiles=false`. Host reinstall/upgrade preserves storage and workspace; explicit uninstall removes them.
3. **Desktop view (`ui/relay.js`).** It calls `daemon.config.proxyRoute` before account operations and each download batch. It stages the platform helper in `workDir` (`plugin-ui/.../telegram-relay/`), sets Unix permissions and starts it with `--state-dir <workspace>/relay`, keeping `cwd` outside the workspace. `workspaceProbe` compares a token in the desktop-visible path against a marker written by `flux.fs`; an unverified workspace blocks startup. Migrate root and old fallback `state/` files into the verified workspace, archiving conflicts there without overwriting the active account. Logout/reset clears the migration archive; host uninstall deletes the whole workspace. Session material, QR codes, media bytes and proxy endpoints must stay out of page RPCs.
4. **Rust helper (`native/`).** `main.rs` dispatches stdio commands, waits for FluxDown to accept a task, then fetches sequential 512 KiB chunks across up to four independently authorized MTProto connections to the media DC (pool cached in `dc-pool.json`), hedging slow chunks (2.2 s delay, 10 s attempt timeout, 5 retries) and prioritizing chunks at active HTTP range reader positions (`chunks::Demand`). `relay.rs` serves `GET`/`HEAD` ranges on `127.0.0.1` (ports `47836..=47846`, else ephemeral), backed by sparse resumable partials in `<save_dir>/.fluxdown-telegram-cache/`. A process exit ends the receiver lease; relay keys rotate on retry/resume.
5. **Resolver (`resolve.js`).** Matches only `http://127.0.0.1:<port>/media/<48 hex>#fluxdown-telegram=<size>`, strips the fragment before HTTP, and returns `ephemeral`, `totalBytes`, `rangeSupported` and `request.maxRangeBytes = 1 MiB` (keep in sync with the relay range window). Never rewrite a remote URL. `main.js` rejects direct task URLs that look like Telegram virtual endpoints.
6. **Proxy.** `ui/relay.js` maps FluxDown's route decision to direct or a fixed `http`/`socks4`/`socks5` endpoint. Reject unresolved routes, PAC, HTTPS proxies and proxy credentials; never silently fall back. `proxy.rs` adapts HTTP/SOCKS4 through a loopback SOCKS5 bridge for `grammers`.

## Key Directories

- `page/` — isolated-world UI/locator (`locator.js`, `telegram.js`) and main-world WebK bridge (`pinned.js`).
- `ui/` — `relay.js` GPUI desktop view: helper staging/process lifecycle, receiver sync, login, proxy route, cache cleanup and logs.
- `native/` — Rust sources, `Cargo.toml` and locked `Cargo.lock`. Build outputs are `bin/telegram-core` on Linux/macOS and `bin/telegram-core.exe` on Windows.
- `icons/` — view icon. `dist/` — generated plugin tree (edit root sources only).
- `.github/workflows/build.yml` — GitHub Actions CI on `ubuntu-latest`: runs `bash ./build.sh` (test/build/pack/validate), uploads the `.fxplug` artifact and publishes tag-triggered releases.
- `.build/` — optional vendored Rust toolchain fallback used by `build.ps1` (gitignored).
- `README.md` — user-facing documentation; `AGENTS.md` — engineering guide; `LICENSE` — GPL-3.0.

## Development Commands

Build on Linux x64 or Windows x64 with stable Rust (edition 2024), Node.js 20+ and the FluxDown plugin SDK. Windows also needs MSVC and Visual Studio C++ build tools; Linux needs a C compiler/linker. From the repository root:

```bash
bash ./build.sh          # Linux (default CI platform)
```

```powershell
.\build.ps1              # Windows
```

Both scripts run `cargo test --locked --release`, build the release helper, copy it to `bin/` (`telegram-core` on Linux/macOS, `telegram-core.exe` on Windows), run `npx --yes fluxdown-plugin-sdk pack` (recreates `dist/` and `<identity>-<version>.fxplug`), rename the archive to `telegram-media-<version>.fxplug`, then run `validate`. `build.ps1` prefers PATH `cargo.exe` and falls back to `.build/cargo/bin/cargo.exe` with vendored `CARGO_HOME`/`RUSTUP_HOME`.

```bash
cargo test --locked --manifest-path native/Cargo.toml
cargo fmt --manifest-path native/Cargo.toml
node --check main.js; node --check resolve.js
npx fluxdown-plugin-sdk dev   # only after building a matching bin/telegram-core or bin/telegram-core.exe
```

Version lives in `manifest.json`, `native/Cargo.toml` and the `telegram-core` entry of `native/Cargo.lock`; keep all three aligned or `--locked` fails. Current version: `1.0.1`. FluxDown SDK 0.7.0 requires `manifest.json` `identity` to remain present and match `^[a-z0-9_-]+@[a-z0-9_-]+$` (`author@name`); do not change it when bumping versions—it is required for in-place upgrades. Build scripts rename the packed archive to `<name>-<version>.fxplug` (`telegram-media-<version>.fxplug`). Keep `fluxdown-plugin.config.json` in sync when adding, renaming or removing packaged files (all `native/src/*.rs`, page/UI scripts, icon, `LICENSE`, `build.ps1`, `build.sh`, and both `bin/telegram-core` / `bin/telegram-core.exe`; the SDK skips whichever helper is absent for the current platform).

## Code Conventions & Common Patterns

- **Module formats.** `main.js`, `resolve.js` and `page/*.js` are self-contained classic-script IIFEs/globals (`flux`, `globalThis.resolve`, `globalThis.fluxdownTelegramLocate`). `ui/relay.js` is an ES module using FluxDown's GPUI runtime (`gpui-kit`, `gpui-base`, `gpui-component`, `fluxdown`). JS uses camelCase; Rust uses snake_case with camelCase serde wire fields.
- **Capability boundary.** Main-world scripts read Telegram state but never call the FluxDown bridge. Isolated page scripts call narrowly scoped RPCs. `main.js` and Rust revalidate caller, origin, type, size and format. Treat page events, RPC arguments and `ctx.pageUrl` as untrusted even if `page/telegram.js` checked them. Retain trusted-user-click checks for download initiation.
- **Errors and state.** Page code maps `{error: "invalid|limited|rejected|..."}` to localized `error*` keys in `UI_MESSAGES` (`page/telegram.js`; languages `en`, `zh-CN`, `zh-TW`, `ru`, `my`). Desktop and Rust messages are Chinese. Rust uses `anyhow` plus `errors::describe` for RPC/flood-wait classification and translation. Keep existing bounds: 512 jobs / 128 queued / 20 creations per minute in `main.js`, 2 desktop transfers, 24 in-flight chunks, up to 4 DC connections.
- **Bounded memory and cancellation.** Use sequential range reads/writes, awaited relay writes for backpressure, `AbortController`, and cleanup on cancel/failure. Never buffer whole media. Bounded range GETs (≤1 MiB) wait until the full window is available before sending headers; unbounded ranges stream. Partial cache expires after 30 minutes and is reused only by the same helper/login; cancellation discards the active partial.
- **Platform invariants.** Stage the Rust helper into the data directory (Windows locks running executables; Unix archives do not preserve modes) and `chmod 755` it via `process.run` on Unix. Keep platform-aware paths in `ui/relay.js` (`process.platform` chooses `.exe` vs plain binary; Unix `file://` URLs must retain their leading `/`). Rust keeps `#[cfg(windows)]` sparse-file IOCTL and `#[cfg(not(windows))]` Unix file creation; `ensure_windows_env` stays Windows-only. Emit only newline-delimited JSON on Rust stdout. Keep the hidden `Label` overlay in `ui/relay.js` for Windows accessibility. Keep the `#fluxdown-telegram=<size>` fragment out of HTTP requests. Do not auto-restart or uninstall FluxDown while relay/download tasks are active.
- **Formatting/attribution.** Run `cargo fmt`. Preserve the Nestor Qin attribution headers in `page/pinned.js` and `page/telegram.js`, GPL-3.0 SPDX headers in Rust files and `resolve.js`, and ship `LICENSE`.

## Important Files

- `manifest.json` — plugin identity, version, permissions (`desktop`, `pageScripts`, `tasks`), resolver match, view and page-script worlds/matches/order.
- `main.js` — RPC/task coordinator and authorization boundary; `resolve.js` — loopback relay resolver.
- `fluxdown-plugin.config.json` — explicit packaged asset list; keep in sync with sources.
- `page/telegram.js` — media selection, UI, progress, polling and translations; `page/locator.js` — locator capture; `page/pinned.js` — WebK main-world bridge.
- `ui/relay.js` — desktop view, helper staging/spawn, login UI, cache cleanup, proxy route selection.
- `native/src/main.rs` — stdio loop, task lifecycle, chunk download/hedging; `relay.rs` — loopback HTTP relay and sparse cache; `account.rs` — session, QR login, DC pool; `lookup.rs` — locator/message lookup and media validation; `proxy.rs` — proxy transport/adapter; `chunks.rs` — chunk planning and demand; `pacing.rs` — flood-wait budgets/cooldowns; `errors.rs` — RPC error classification/translation.
- `README.md` — user-facing purpose, features, install/login/proxy/build instructions and architecture diagram; update with behavior or architecture changes.
- `LICENSE` — GPL-3.0, required in shipped assets; `build.sh` — Linux/macOS build pipeline; `build.ps1` — Windows build pipeline; `.github/workflows/build.yml` — Linux CI build and release publishing (`v*` tags).

## Runtime/Tooling Preferences

- FluxDown supplies `flux` and GPUI. The helper targets Windows x64 and Linux x64 and needs no separately installed interpreter. Rust edition 2024 with dependencies locked by `native/Cargo.lock` (`--locked`). GitHub Actions builds on `ubuntu-latest` by default; Windows remains supported through `build.ps1`.
- Proxy routes: direct, HTTP CONNECT, SOCKS4 and SOCKS5 only. Reject unresolved routes, PAC, HTTPS proxies and proxy credentials; never silently fall back. Route changes are rejected while downloads run.
- Session/relay state (`account-rust.json`, `dc-pool.json`, `peer-cache.json`, `relay-state.json`) lives in `stateDir` (`plugins-work/<encoded>/relay`, passed via `--state-dir`), not `plugin-ui`. Keep it private. `account.rs` `state_file(name)` resolves under `STATE_DIR`; `ACCOUNT_GATE` epoch invalidation guards writes (`reset`/`invalidate_account_files`/`persist_new_session` use `invalidate_with`, bumping epoch and serializing under the lock). Login (`account::login`) reuses a restored session when `is_authorized` is `Ok(true)`, bails without deleting files on restore failure/non-expiry error, and only clears pool/peers inside `persist_new_session` after the new `account-rust.json` is atomically persisted. `Logout|Reset` (only when no tasks running) clear session/pool/peer/partials. Never move `cwd` or staged binary into `plugins-work`.
- Partial `.part` files stay in `<save_dir>/.fluxdown-telegram-cache/` (follows download disk). `relay-state.json` (`StateFile` `roots`, `MAX_CACHE_ROOTS=32`, filtered by `cache_root` requiring `.fluxdown-telegram-cache` basename) remembers cache roots; `register_cache_root` (`Action::Cache` `save_dir`, sent by `ui/relay.js` `requestCache` from `settings.saveDir`) and `open_writer` add roots. `sweep_orphans` runs on start and 30 s tick and removes only untracked (not in `jobs`/`partials`), non-symlink `valid_cache_name` files with mtime age ≥ 30 min (cap 256/pass).
- Upgrade in place with the same plugin identity (`manifest.json` `identity` must stay stable). Host preserves `plugins-work` and `flux.storage` on install/reinstall/upgrade; only `uninstall` purges them. Host never deletes `plugin-ui/<encoded>` or task history rows, and never runs plugin code at uninstall — document leftovers rather than trying cross-directory deletion. Never auto-delete another identity's `plugin-ui`/`plugins-work` folders. Closing the Telegram tab after desktop acceptance leaves the job in FluxDown.

## Testing & QA

- **Rust:** 56 inline tests in 7 `#[cfg(test)]` modules (`account.rs` 3, `chunks.rs` 6, `errors.rs` 5, `lookup.rs` 9, `main.rs` 13, `proxy.rs` 4, `relay.rs` 16) cover DC pool sharing/write-gate epochs, replacement session atomic persist ordering, chunk demand/resume, error classification, link/media policy, PeerIndex write-gate epochs and stale-peer classification, `--state-dir` parsing, orphan `.part` TTL sweep, hedging/retry/cancellation, proxy handshakes/forwarding (including post-CONNECT header tunnel bytes), and loopback HTTP/cache lifecycle. Run `cargo test --locked --release --manifest-path native/Cargo.toml --target-dir native/target` (as both build scripts do) or `cargo test --locked --manifest-path native/Cargo.toml`. CI executes them on Linux; run locally on the platform you are changing. `pacing.rs` has no direct tests (pacing is exercised indirectly via `main.rs`).
- **JS:** no npm test or lint script and no coverage threshold. Check syntax with `node --check`; `npx fluxdown-plugin-sdk validate` is the packaging gate. The entire JS layer (`main.js` validation, `resolve.js`, `ui/relay.js`, page scripts) requires manual verification.
- **Manual QA checklist (FluxDown + Telegram Web):**
  - Test a direct media URL and a page-only blob/virtual URL; confirm both produce a FluxDown task and the expected file.
  - Exercise WebA (`/a/`, `webz.telegram.org`) and WebK (`/k/`, `webk.telegram.org`) selectors, including stories and pinned audio when changed.
  - For streamed files, verify closing the page after handoff keeps the desktop download running; check completion, byte/range integrity, progress, cancel/retry cleanup, and relay inactive/restarted behavior.
  - Test ordinary channel/group media with saving restricted: even direct URLs with restriction markers must use desktop message lookup. Verify protected private chats, restricted stories and self-destructing media remain blocked.
  - Check chosen route, login, missing-message link prompt and logs in **Telegram 推流**; a failed proxy must never trigger a browser download.
- **Release checklist:** bump version in all three files, run `cargo fmt`, then `bash ./build.sh` (Linux) or `.\build.ps1` (Windows), install the `.fxplug` (or load the repo root as a dev plugin), approve permissions, enable page scripts and refresh Telegram. Commit and push to `kohirei/fluxdown-telegram`, then push a `v<version>` tag matching `manifest.json` to trigger `.github/workflows/build.yml` (Ubuntu/Linux), which rebuilds, validates, requires exactly one `.fxplug`, and publishes a non-draft, non-prerelease, Latest GitHub Release with exactly one `.fxplug` asset per FluxDown plugin publishing rules. Remove old `.fxplug` archives and local build caches before publishing.

Useful upstream references: [FluxDown plugin overview](https://fluxdown.com/docs/zh/plugins/overview/), [page scripts guide](https://fluxdown.com/docs/zh/plugins/page-scripts-guide/), [plugin SDK CLI](https://fluxdown.com/docs/zh/plugins/sdk/), and [original Telegram downloader](https://greasyfork.org/zh-CN/scripts/446342-telegram-media-downloader).
