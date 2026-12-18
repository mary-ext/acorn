# Phoenix internals

notes on Discord Phoenix on x86-64 Linux (`discord-phoenix`) and AArch64 macOS (`Discord.app`),
verified against Stable (2.0.101321) and Canary (2.0.101605–2.0.101718) binaries unless noted.

## binary and runtime

- **Linux:** `bin/discord-phoenix` is a stripped ~400–430 MB x86-64 PIE ELF
  (`RUNPATH=$ORIGIN/../lib/discord-phoenix`), dynamically linked only to glibc, `libstdc++`,
  `libgcc_s`, `libm`, and `libxkbcommon`. `.eh_frame_hdr` (~730k–800k sorted function starts) and
  `R_X86_64_RELATIVE` relocations (~1M pointers) survive stripping.
- **macOS:** `Discord.app/Contents/MacOS/Discord` (and channel variants) is a stripped ~324 MB thin
  `arm64` Mach-O with Hardened Runtime (`flags=0x10000(runtime)`). `LC_FUNCTION_STARTS` and
  `LC_DYLD_CHAINED_FIXUPS` (`DYLD_CHAINED_PTR_64_OFFSET`) survive stripping; `acorn-locate` parses
  both thin and universal Mach-O binaries and scans AArch64 `adrp`+`add`/`ldr`/`str` and `adr`
  references.
- Rust dependencies are statically linked (`tokio` 1.54, `reqwest` 0.12, `http` 1.5, `rusqlite` 0.40
  / SQLite 3.53.2). memory comes from the system allocator (glibc `malloc`/`free` on Linux,
  `libmalloc` on macOS, where `malloc_size` rounds larger zones up to 16 KB), so allocations can
  cross between `libacorn` and Phoenix (verified at runtime by `rest/types.rs`).
- compiler inlining settings and `#[repr(Rust)]` field layouts change across builds even on the same
  `rustc`, breaking machine-code signatures, hardcoded field offsets, and adjacent `.rodata` string
  anchors.

## gateway

- every signed-in account (including silent background accounts) sends an uncompressed JSON
  `OP 2 IDENTIFY` frame on connect through `libdiscord_gateway`'s `SocketSink::start_send`, the
  second method (slot 4, offset 32) of a 4-method `dyn Sink` vtable (`size=120`, `align=8`).
- `start_send` references `"assertion failed: this.state.is_none()"`; the gateway connect function
  boxing `SocketSink` references `"gateway connect adopted the early socket"`.
- `start_send` receives `item: *mut WsMessage`, whose `Text(String)` payload holds
  `{"op": 2, "d": { "token", "properties", ... }}`. `properties` matches HTTP `x-super-properties`
  byte-for-byte apart from trailing gateway-only keys (`is_fast_connect`,
  `gateway_connect_reasons`).
- Phoenix also stores incoming gateway event handlers in two `.data.rel.ro` tables of 24-byte
  `{ name: &str, handler: fn }` entries (91 and 90 entries, 181 distinct events), though `READY` and
  `READY_SUPPLEMENTAL` bypass those tables. acorn no longer hooks them now that `IDENTIFY` gives
  both active accounts and their credentials directly.

## HTTP transport

- every API request goes through `ReqwestTransport::send(&self, request) -> Pin<Box<dyn Future>>`,
  the first method (slot 3, offset 24) of a single 5-method trait-object vtable (`size=192`,
  `align=8`).
- `send` (and a couple of functions it inlines into) references the error string
  `"a host file body needs the host's transport"`; `send` is the only vtable first method that does.
- `Request` is ~45 words, compiler-ordered. `rest/shape.rs` infers field positions from Phoenix's
  first requests:
  - `http::HeaderMap` entries `Vec` and Robin Hood index table (`http` 1.5 and 1.6 lay out
    `HeaderMap` differently, but keep the same entry and table formats, so both are located
    independently)
  - URL `String`, `http::Method` (lowest byte is `http`'s discriminant: GET=1, POST=2, PUT=3,
    DELETE=4, PATCH=8), body enum, `Arc<str>` route template (`/channels/:id/messages`)
  - stateless redirect policy `Arc<dyn Fn>` (vtable `[0, 0, 1, fn]`), monotonic request sequence,
    and per-account ID word
- every authenticated request shares the same base headers (including `authorization`,
  `x-super-properties`, and fixed `referer: https://discord.com/channels/@me`). intersecting two
  plain GETs filters out per-request headers (`x-context-properties`, `x-science-test`, etc.).
- per-account request differences:
  - `authorization` token (prefix is base64-encoded user ID)
  - `launch_signature` in `x-super-properties` (`client_launch_id` is shared across accounts;
    background accounts not yet focused omit `client_heartbeat_session_id` and have
    `client_app_state: "unfocused"`)
  - the per-account number word in `Request`
- on startup Phoenix sends ~30 GETs for the front account, but background accounts may stay silent
  for minutes (only sending `/science`). intersecting a background account's `IDENTIFY` `properties`
  keys against an observed HTTP `x-super-properties` yields its exact HTTP `x-super-properties`
  without scanning its store or hardcoding field names.
- `send`'s boxed future must be polled on `libdiscord` tokio threads, which park in libc
  `epoll_wait` on Linux or `kevent` on macOS (one thread at a time).
  - on Linux, `libacorn.so` exports `epoll_wait` (calling libc's via `dlsym(RTLD_NEXT)`) and
    registers a private `eventfd`.
  - on macOS, `libacorn.dylib` interposes `_kevent` via `__DATA_CONST,__interpose` (not
    `__DATA,__interpose`, which arm64 dyld ignores) and wakes it with a private `EVFILT_USER` event.
    `mio` `dup()`s the kqueue fd between `Registry` and `Poll`, so the hook records `kq` on both
    registration and wait calls and matches wakeups by unique `EVFILT_USER` ident.
- on AArch64, `SocketSink::start_send` and `Future::poll` / `Stream::poll_next` use the indirect
  result register `x8` (`sret`), while `ReqwestTransport::send` returns the 16-byte trait-object
  `Future` directly in `(x0, x1)`. `abi.rs` uses `#[unsafe(naked)]` tail-call trampolines and inline
  `blr` to preserve `x8` without needing `MAP_JIT`.
- Rust writes minimally into the `poll` output buffer: `Pending` and stream-end write one word
  (distinguished via `0xa5` sentinel fill, waker retention, and observing a subsequent non-tag
  result); a response writes headers, status/HTTP version, and a boxed body `Stream` yielding
  `bytes::Bytes` chunks. error variants can contain heap boxes that look like streams, so a response
  is only touched once headers, table, status, and stream are all validated. on arm64 macOS,
  uninitialized `HeaderMap` `Danger::Green` padding words can hold readable heap pointers, so
  `Shape::learn` ignores words inside the `HeaderMap` span when checking for unknown fields.

## storage and accounts

- data folder is `<channel>/phoenix/` beside `phoenix-<version>/`, or `$LIBDISCORD_DATA_DIR`.
- `accounts.json` lists signed-in accounts; `device_prefs.json` stores `desktop.main_account` (the
  last-switched main-window account; opening another account via New Window doesn't change it).
- tokens live in the keyring under service `com.discord.libdiscord.storage.integrated`:
  - on Linux, per-account entries with username `multi:<user ID>:token` (`application=rust-keyring`,
    `target=default`). a bare `<user ID>:token` only signs in the main account and, alongside
    `multi:`, can spawn a second client for it.
  - on macOS, a single Keychain generic password item with account `libdiscord:secrets` holding JSON
    `{"v":1,"entries":{"multi:<user ID>":{"token":"<token>"}}}`.
- `store/<user ID>/cache.sqlite` is SQLite 3.53.2 (`user_version = 10`), opened with
  `journal_mode = WAL`, `synchronous = NORMAL`, `auto_vacuum = INCREMENTAL`, `foreign_keys = OFF`.
  - all 21 tables except `messages` are `WITHOUT ROWID`
    `(k TEXT PRIMARY KEY NOT NULL, v BLOB NOT NULL)` with UTF-8 JSON values in `v`.
  - snowflake keys are zero-padded to 20 digits; scoped tables (`channels`, `members`,
    `channel_topics`) use `<guild_id>:<id>`, with `00000000000000000000:<channel_id>` for DMs.
- undocumented channel type `20` appears on real servers (no topic, parent, or last message);
  Phoenix strings name it an app channel (`AppChannelPage`, `APP_CHANNEL_SELECT_APPLICATION`).

## launching and updating

- **Linux:** the desktop entry runs `/usr/bin/discord-canary --url -- %u` (a Rust launcher binary).
  it reads `launcher.conf`, `launcher_settings.toml` (`distribution = "phoenix"`), and
  `install-state/phoenix.toml` (`next = "<version>"`), then runs
  `<channel>/phoenix-<version>/DiscordCanary`, a shell script that `exec`s `bin/discord-phoenix`.
  `LD_PRELOAD=/path/to/libacorn.so` passes through the launcher and shell wrapper untouched because
  `libacorn.so`'s `init` returns early before `leave_preload()` for any executable other than
  `discord-phoenix`. `acorn install` adds this to user `.desktop` overrides in
  `$XDG_DATA_HOME/applications/`.
- **macOS:** Phoenix ships with Hardened Runtime, which blocks `DYLD_INSERT_LIBRARIES`.
  `acorn install` creates a launcher `.app` bundle per channel in `~/Applications/`
  (`Discord (Acorn).app`, etc.) that maintains an ad-hoc-signed APFS clone of the latest
  `phoenix-<version>/*.app` under `~/Library/Application Support/acorn/apps/<channel>/`, injects
  `LSEnvironment.DYLD_INSERT_LIBRARIES` + `LIBDISCORD_DATA_DIR`, and launches it via `open -a`.
  Phoenix re-execs itself once unless `DISCORD_DESKTOP_MALLOC_REEXEC` or all four `Malloc*` vars
  from `Info.plist` (`MallocNanoZone`, `MallocSpaceEfficient`, `MallocAggressiveMadvise`,
  `MallocMaxMagazines`) are set; `libacorn.dylib` waits for the final image before stripping itself
  from `DYLD_INSERT_LIBRARIES` so `arm64e` child processes aren't killed by dyld.
- **Linux restarts:** Ctrl+R and restart-requiring settings log
  `restart: starting this app's own executable` and `posix_spawnp`
  `discord-phoenix --phoenix-linux-relaunch <pid> <exe> 0` with an explicit `envp`. the helper waits
  for `<pid>` to exit, then `posix_spawnp`s `<exe>` with no arguments. Phoenix also spawns itself
  for non-restart helpers (`/proc/self/exe --gst-vulkan-probe`), so `libacorn.so` matches both the
  Phoenix executable and the parent PID in `argv`. the updater's restart
  (`updater: restarting into the update`) hasn't been traced; its strings reference both the
  relaunch helper and `DISCORD_LAUNCHER_PATH`.
- **macOS restarts:** `--phoenix-mac-relaunch` hasn't been traced yet, and `libacorn.dylib` doesn't
  follow self-restarts.

## sandbox and protocol quirks

facts needed by `mock/` and `test/`:

- release builds (built without `libdiscord-dev`'s `dev` feature) refuse to start if endpoint
  overrides (`LIBDISCORD_API_BASE`, `LIBDISCORD_GATEWAY_URL`, `LIBDISCORD_WEB_ORIGIN`, etc.) are
  set. intercepting traffic requires DNS overrides (`/etc/hosts` in Linux userns, or a
  `DYLD_INTERPOSE` shim on macOS) and a trusted CA (`SSL_CERT_FILE` on Linux;
  `SecTrustEvaluateWithError` anchored to a CA with `basicConstraints=CA:TRUE` and a server cert
  with `extendedKeyUsage=serverAuth` on macOS, because
  `rustls_platform_verifier::verification::apple` enforces Apple's EKU rules).
- Phoenix connects to the gateway using JSON over `zstd-stream`, identifying with capabilities
  `1767421` and `has_client_mods: false`.
- Phoenix renders a "No Access" screen unless `READY`'s `apex_experiments` includes
  `2026-12-phoenix-app-access-desktop` (hooks still load on that screen).
- guilds in `READY` with `owner_configured_content_level: null` are dropped; that field (not
  `nsfw_level`) triggers age-restriction prompts.
- UI automation: Phoenix exposes an AccessKit tree over AT-SPI once `org.a11y.Status.IsEnabled` is
  `true` on D-Bus, with stable IDs (`chat-composer`, `rail-guild`, etc.). AT-SPI clicks work, but
  setting composer text is a no-op despite reporting success — typing requires real key events
  (`libei`). gamescope drops modifier keys on `libei` Wayland input (e.g. Shift+k types `k`), so
  `e2e.ts` triggers a restart via Settings → Voice & Video → Diagnostic Settings → Debug Logging.
