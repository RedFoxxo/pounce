# Changelog

Versions follow [Semantic Versioning](https://semver.org/). The version lives in
`Cargo.toml` and is reported to MCP clients in the server handshake.

## 2.2.3 — 2026-12-22

- After a 502, 503 or 504, or an unreadable answer, a write says that it may have
  been applied and to check first. It said "try again shortly", which could
  create a second card, comment or time entry.

## 2.2.2 — 2026-12-22

- **Security: card tools no longer change projects, programs or teams.**
  `write_update_card`, `write_set_custom_fields`, `write_set_state`,
  `write_set_role_effort` and `write_team` took any id Targetprocess knows, so
  they could edit what only the `admin_` tools should. They now refuse it before
  anything is sent.
- Items nested in a `fields` or collection argument can link a project, user or
  other administration resource by `Id`, no longer create one.

## 2.2.1 — 2026-12-18

- The release builds the Claude Desktop bundle again. 2.2.0 was tagged but
  never published: the bundle step could not run the downloaded binaries to
  read the tool list. Everything listed under 2.2.0 ships in 2.2.1.

## 2.2.0 — 2026-12-18

- TLS prefers post-quantum key exchange (X25519MLKEM768) with aws-lc-rs instead of
  ring. The Linux x86_64 release binary grows from 7.6 MB to 9.8 MB (7,637,624 to
  9,786,800 bytes).
- MCP layer moved to the shared `mcp-den` crate; no change for clients.
- **`read_changes`** (cards toolset, 35 tools): what changed since a date or
  time, as compact text grouped by person or card: state moves, new cards, other
  field changes, comments, time logged (`Times` and the custom `TimeRecord`
  type). A digest, not a log: changes to one card by one person within two
  minutes are one line, one change to many cards is one line, computed fields
  are left out, and the answer opens with counts per person; 40 events per page.
  Scope by project, team or person (`"me"`), page with `offset`; stays under
  100 KB. Assignment changes are not recorded by Targetprocess and are not listed.
- **`dryRun: true`** on every card write and delete tool: resolves names as
  usual, then answers with the requests it would send, how names resolved and the
  side effects it predicts, and sends no POST or DELETE.

- **Cancellation.** `notifications/cancelled` stops the running tool call (a
  long paged read stops hitting Targetprocess) and sends no answer for it.
- **Writes to one card are serialized** across concurrent tool calls, so two
  writes (for example tags and an assignment) cannot lose each other's update.
- **Answers are cut at 100 KB.** A long list loses items from its end and says
  so (`truncated: true`, `truncatedBy: "bytes"`, `shown`, `hint`); any other
  oversized answer becomes a `preview`.
- **Names in writes are matched by word prefix.** "Ann" no longer resolves to
  "Joanna" for `write_assign`, `write_unassign`, `write_team`, states, roles,
  projects and the like; it answers with the close candidates instead. Reads
  keep the looser match. Letters with no accent form (`ł`, `ø`, `đ`, `ß`, `æ`,
  `œ`) now match their plain spelling: `Lukasz` finds `Łukasz`.
- **Transient failures:** GET requests are retried twice on 429, 502, 503, 504
  or a dropped connection (jittered backoff, `Retry-After` honoured up to
  10 s); writes are never retried. Connecting times out after 10 s. A 401, 403
  or 429 says what to check.
- Raw writes (`write_create`, `write_update`, `write_bulk`, collection tools)
  refuse to send when the instance's metadata could not be read, instead of
  validating against the committed snapshot of another instance.
- A `null` for an optional parameter counts as left out. `from`, `to` and
  `date` must be real calendar days.
- Lists are deduplicated by `Id` across pages; `read_search` keeps to its
  `limit` when the query is a card number.
- `tools/list` annotations: `write_assign`, `write_unassign`, `write_team`,
  `write_update_card`, `write_update`, `write_bulk` and `write_storage` are
  marked destructive; `write_set_state`, `write_set_role_effort` and
  `write_set_custom_fields` are marked idempotent.
- Very deeply nested HTML in a description can no longer crash the server;
  log lines go to stderr from a separate thread, so a client that never reads
  stderr cannot stall it.
- The Claude Desktop bundle lists only the default (`cards`) tools in its
  manifest, not all 58.
- Release files carry GitHub build provenance attestations
  (`gh attestation verify <file> --repo RedFoxxo/pounce`).

- **MCP 2026-07-28.** Clients of the new stateless revision work: they skip
  the handshake, name their version in each request's `_meta`, and can ask
  `server/discover` what the server supports. Clients of 2025-11-25 and
  earlier keep the `initialize` handshake as before. The server no longer
  claims `tools.listChanged`, which it never sent.

## 2.1.0 — 2026-11-30

- **Breaking: only the `cards` toolset by default.** With `POUNCE_TOOLSETS` unset
  or empty, pounce lists the 34 card tools (about 5,900 tokens per request)
  instead of all 58. To keep the generic and administration tools, set
  `POUNCE_TOOLSETS=cards,raw,admin`.
- README rewritten: a quick start, a table per install method and toolset,
  current upgrade notes, and Targetprocess 2611.4 as the tested version.

## 2.0.1 — 2026-11-30

- Every tool description says what the tool answers, when to use it and which
  neighbouring tool to use instead, and every parameter (nested ones too) has
  a description. Tool names, parameters and behaviour are unchanged.
- Every tool carries MCP annotations: reads are `readOnlyHint`, deletions and
  removals `destructiveHint`, and none is `openWorldHint` (pounce talks only to
  your Targetprocess instance).

## 2.0.0 — 2026-11-30

The same server, rewritten in Rust: one executable without Node.js, about 7 MB
of memory when idle and 17 MB with the API metadata loaded, instead of about
79 MB plus `npx`'s own process (about 54 MB).

- **Breaking: installed as a program, not through npm.** Each release on GitHub
  has binaries for Linux (x64, arm64; static, any distribution), macOS (Apple
  silicon, Intel) and Windows (x64), with `SHA256SUMS`. Clients start `pounce`
  instead of `npx -y @redfoxxo/pounce@1`; the npm package stays at 1.2.0. See
  "Install" in the README.
- **Install scripts:** `curl -fsSL …/install.sh | sh` (Linux, macOS) and
  `irm …/install.ps1 | iex` (Windows) install or update pounce and add it to
  your PATH.
- **Claude Desktop:** each release has `pounce.mcpb`, a one-click bundle that
  asks for the instance URL, the access token and the optional settings.
- **MCP Registry:** listed as `io.github.RedFoxxo/pounce`, updated by every
  release.
- From source: `cargo install pounce-mcp` (the name `pounce` is taken on
  crates.io; the program is still `pounce`). A Dockerfile builds a container
  image.
- Tool names, parameters and environment variables are unchanged, and the
  tool calls recorded from the 1.2.0 tests send the same requests and give the
  same answers, except for the changes below.
- **Breaking: unknown argument keys are refused.** 1.2.0 dropped them silently,
  so a misspelt key (`result` for a test step's `expected`) lost its value. The
  error names the allowed keys and suggests a close one. Free-form maps
  (`fields`, `customFields`) still take any key.
- **Changed: `delete_card` reports what happened to the children.** Targetprocess
  deletes some child cards with their parent (a story's tasks) and keeps others
  without a parent (a feature's stories). The answer's `children` lists them as
  `deleted` and `kept` instead of 1.2.0's `hadChildren` counts.
- A parent state reported as unchanged carries a note: Targetprocess may move it
  a few seconds after the write.
- `read_meta` reports the catalog as `live` on Targetprocess 2611 and later,
  whose `Context/meta` is an HTML page; pounce uses its built-in entry for
  `Context` alone.
- `pounce --version` and `pounce --help`.
- Starts in milliseconds and needs no network until the first tool call (`npx`
  checked the registry on every start).

## 1.2.0 — 2026-11-19

- No requests at startup: the instance's API metadata is read lazily, one
  resource at a time, the first time a tool needs it, instead of about 270
  requests every time the server starts. Concurrent calls share one load. A
  failed load is retried on the next call (the built-in snapshot stands in
  meanwhile) instead of leaving the snapshot in use until restart.
- Smaller tool list: pounce answers `tools/list` without the SDK's `$schema`,
  `execution` and default-only schema keywords, marks only read tools
  (`readOnlyHint`), and publishes name-or-id parameters as plain strings
  (numbers are still accepted). The serialized list shrinks from 23,400 to
  16,200 bytes for `cards` and from 41,500 to 29,800 for all 58 tools (about
  4,050 and 7,450 tokens at 4 bytes per token).
- `write_create_card` and `write_update_card` no longer echo the description
  you just sent (it is still verified); `read_card` omits an empty
  `customFields`.
- `read_my_work` no longer loads the whole user list to look up the current
  user a second time.
- A `POUNCE_TOOLSETS` with no names (e.g. `,`) is now a startup error instead of
  a server with no tools.
- Converting a pathological description (many unclosed tags or comments) to
  Markdown is linear instead of quadratic; a 60 KB one took seconds before.
- A `__proto__` key in a Targetprocess payload or a custom field named
  `__proto__` is kept as data.
- The built-in catalog snapshot drops field descriptions and the `canGet` flag,
  which nothing used: 1.38 MB → 0.92 MB in the package.
- Dependencies: `@modelcontextprotocol/sdk` 1.32.2 and `zod` 4.6.7 (security
  advisories), `vitest` 5.1.1; `npm audit` reports no vulnerabilities.
- README: setup follows the current opencode config (`mcp.servers`,
  `permissions` rules); the stale version line is gone. CI runs typecheck, tests
  and build on `main`, `stable` and pull requests.

## 1.1.0 — 2026-11-06

- Toolsets: `POUNCE_TOOLSETS` (`cards`, `raw`, `admin`, comma-separated) limits
  the tools pounce registers. Unset, all 58 are registered as before;
  `POUNCE_TOOLSETS=cards` registers the 34 card tools.
- Shorter tool descriptions: one sentence each, with the rules that matter
  before a call moved into the parameter they concern. Listing all 58 tools
  now costs about 8,000 tokens instead of 11,200 (about 4,450 for `cards`).
- Id parameters publish a compact `{"type":"number"}` schema; numeric strings
  are still accepted.

## 1.0.1 — 2026-09-23

- Markdown descriptions and comments: `write_create_card`, `write_update_card`
  and `write_comment` take `format: "markdown"` (also `html` or `text`), and
  pounce stores the text as a Targetprocess Markdown description. Before, plain
  Markdown was escaped and showed its `**` and `#` literally.
- Rich-text fields are read back as light Markdown instead of flattened text:
  headings, bold/italic/strikethrough, code and code blocks, links, images,
  nested bulleted and numbered lists, quotes, tables and rules survive.
  Colours, fonts and alignment have no Markdown form and are dropped from the
  read-back only; Targetprocess keeps them.
- After a rename, `write_update_card` shows the new name and `renamedFrom`.

## 1.0.0 — 2026-09-23

First release.

- 58 tools in four permission tiers (`read_`, `write_`, `delete_`, `admin_`).
- Generic tools driven by the instance's own API metadata, with a committed
  snapshot as fallback: every resource, operation and collection is reachable.
- Workflow tools that take names instead of ids and enforce the team rules:
  effort per role with rollup reporting, default assignments cleared on
  creation (including late ones), parent side effects reported, projects
  inherited, every write read back.
- REST v2 queries, change history, RESTful storage, conversions, deleted items,
  attachment upload and undelete.
- Time logging and reading use standard Time entries, or a custom `TimeRecord`
  type on instances that track time that way (chosen per process).
- Verified end to end against a live Targetprocess instance.
- Setup instructions for opencode, Claude Code and other MCP clients.
