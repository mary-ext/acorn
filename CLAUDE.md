acorn lets AI agents read Discord over stdio MCP, specifically Phoenix, Discord's new Rust client.

the goals, in order:

1. injection that needs no fixing when Phoenix updates, especially with the Canary branch.
2. every account Phoenix signed into, in each running Discord, as an instance of its own.
3. running beside Sunbird and Phoecord, as best effort.

## structure

- `crates/acorn-platform`: shared OS paths, Discord channels, build path parsing, and process
  helpers.
- `crates/acorn-locate`: finds what to hook in the executable on disk (`Binary`, container parsers
  in `format/`, ISA scanners in `arch/`), for the loader and `acorn check`.
- `crates/acorn-loader`: `libacorn` (`libacorn.so` on Linux, `libacorn.dylib` on macOS). OS-specific
  entry point, memory, and reactor hooks live in `platform/`; `rest/` observes accounts from gateway
  `IDENTIFY` frames and sends GETs through Phoenix's transport, and `server.rs` serves them on a
  socket.
- `crates/acorn-cli`: `acorn mcp`, `acorn install`, `acorn uninstall`, `acorn status`, `acorn env`,
  and `acorn check`, with OS-specific launch integration and process inspection in `platform/`.
- `crates/acorn-mcp`: the stdio MCP server. `instances.rs` picks the account, `discord/` reads the
  cache and the API, and `tools/` has one file per tool.
- `mock/`: the fake Discord. `mock/README.md` covers it.
- `test/`: `sandbox.sh` runs a real client against `mock/`. `e2e.ts` checks acorn through
  `acorn mcp`, and `tour.ts` checks `mock/` by clicking through the client.

## documentation

- `docs/design.md`: how the pieces fit, and the rules they follow. read it before changing the
  loader or the socket.
- `docs/phoenix.md`: how Phoenix works inside, what was measured, and what was tried. read it before
  adding a hook, and record new findings there.
- `docs/client-mods.md`: running beside Sunbird and Phoecord.

## tooling

- manage runtimes and package managers (Rust, Node.js, pnpm) with mise
- `mise run build`: `libacorn` and `acorn`
- `mise run check`: format check, clippy, Rust tests, oxlint (which typechecks) and `mock/`'s tests
- `mise run e2e <build folder>`: the sandbox test. run it on a Stable and a Canary build before
  calling a change to the loader done
- `pnpm run fmt`: format (oxfmt)
- `cargo fmt`: format
- inspect packages with `pnpm view <package>` before adding a new dependency

## gotchas

- test in the sandbox. ask the user first when trying to run it on a real Discord instance.
- Phoenix replaces its build folder when it updates. look up `phoenix-*` each time.
- each sandbox run leaves a work folder in `$TMPDIR`, with the logs in `home/acorn/acorn.log`,
  `home/discord.log` and `home/traffic.ndjson`, which has everything the client and `mock/` said.
- in the sandbox, Phoenix rewrites `accounts.json` after signing in, so names can differ between
  runs. match accounts by ID.
- when Phoenix can't read a reply it drops it and says so in `discord.log`, like `decode failed` or
  `didn't decode`.
- under Wayland, gamescope 3.17.0 sometimes crashes when one of the client's popups closes. `tour`
  uses X11 for that reason.
- to look for memory errors, run `e2e` with `MALLOC_CHECK_=3 MALLOC_PERTURB_=165` and
  `/usr/lib/libc_malloc_debug.so.0` before `libacorn.so` in `LD_PRELOAD`, in `test/inside.sh`.
- `libacorn.so` exports `epoll_wait`, `posix_spawn`, and `posix_spawnp` on Linux (finding libc's
  with `dlsym(RTLD_NEXT)`); `libacorn.dylib` interposes `_kevent` on macOS via
  `__DATA_CONST,__interpose`.
- on macOS, `test/sandbox.sh` runs headlessly by default (suppressing notifications, Dock/tray
  icons, focus stealing, and visible windows); pass `WINDOW=1` to show the window.

## code style

### formatting and naming

- name new TypeScript files in kebab-case and new Rust files in snake_case.
- indent with tabs (spaces allowed for diagrams in comments)
- use single quotes for strings; reserve template literals for localization (user-facing strings,
  error messages)
- add trailing commas
- order type and object fields from identity to behavior: discriminant → identifiers → names →
  description → classification/status → data/values → metadata/references → methods

### structure and control flow

- always use braces for control statements, including single-line bodies
- use bare blocks `{ }` to group related logic and limit variable scope
- use `switch` instead of `if`/`else if` chains when branching on a single discriminant
- use `if` instead of complex ternaries
- delimit sections in larger files with `// #region <name>` and `// #endregion`
- prefer direct imports over barrel modules unless tree-shaking is verified to have negligible or no
  bundle-size impact

### functions and parameters

- prefer arrow functions; use method shorthand for object and class methods
- make a parameter optional only if callers both pass and omit it; require always-passed parameters
  and remove unused defaults
- split distinct behaviors into separate functions instead of switching behavior on a boolean flag
  or a parameter's presence
- use positional parameters when types and order are clear; use an options object for boolean flags,
  confusable same-typed parameters, or 2+ optional/defaulted parameters

### types and mutation

- use `as Type` or `as const` only to resolve TypeScript errors when no cleaner solution exists
- never mutate arguments or values reachable through them, copy first. mutate only owned values
  (locals, clones, newly created objects) or when the function's name and JSDoc explicitly promise
  it

## commits

- format: `<type>: <summary>` — no scopes; append `!` for breaking changes (e.g. `feat!: ...`)
- one logical change per commit; choose the type for the whole change and include related tests and
  comments
- allowed types:
  - `feat`: public API additions
  - `fix`: bug fixes
  - `refactor`: restructuring without behavior changes
  - `docs`: Markdown documentation
  - `chore`: build, tooling, dependencies, mass autofixes, or standalone tests/comments/JSDoc
- add a body only to explain _why_ when it isn't evident from the diff; keep it brief

## documentation

### prose and comments

- use lowercase in READMEs, comments, JSDoc, and commit messages, except for proper nouns, acronyms,
  and 'I' (user-facing text such as UI copy and error messages is exempt)
- omit boilerplate and obvious restatements in docs and user-facing messages (except where required
  by JSDoc); keep shared explanations in one place
- comment only non-trivial code, explaining _why_
- leave CSS uncommented except for substantial workarounds (browser bugs, non-obvious hacks),
  stating what they work around

### JSDoc

- document all new publicly exported functions, methods, classes, fields, and enums
- include a description, `@param` for every parameter (no dash after the name), `@returns` when
  returning a value, and `@throws` when throwing — even when brief or obvious, to keep hovers and
  generated docs uniform
- describe the caller-facing contract and preconditions; keep implementation details and rationale
  in regular comments unless they constrain callers
- keep obvious descriptions to one line and focus detail on what the signature doesn't convey
- for conventional signatures like React components: describe what the component is for (not what it
  renders or how it looks), omit `@param`/`@returns`, and document props on the props type's fields

## scratch workspace

- use root `.research/` (gitignored; create if absent) instead of `/tmp` or committed files for
  experiments, analysis, plans, and reference material (e.g. cloned Git repositories) — it is local
  and disposable, so never reference its paths or depend on its contents in committed code,
  documentation, or commit messages
