# CLAUDE.md

Guidance for working in this repository.

## What this is

**pounce** is an MCP server for the [Targetprocess](https://www.ibm.com/products/targetprocess)
REST API, built from scratch to replace an older fork
(`SerhiiMaksymiv/targetprocess-mcp-server`), which has been retired.

Goal: **full coverage.** If Targetprocess exposes an operation, pounce can
perform it. Coverage is achieved in two layers (see "Architecture"), not by
registering one tool per endpoint.

Status: version 2.1.0 (59 tools in three toolsets; only `cards` by default), the
Rust rewrite of the TypeScript 1.2.0 with the same tools. Released as one executable
(GitHub Release binaries, install scripts, Claude Desktop bundle, crates.io
`pounce-mcp`); clients run `pounce`. Build, test and release steps are in
`DEVELOPMENT.md`. See "Status and remaining work" at the end.

## Why a rewrite — lessons from the old server

Every rule below exists because the old server broke on it. Do not reintroduce
any of these.

| Failure in the old server | Rule in pounce |
|---|---|
| `get_processes` read v2 `items` from a v1 `Items` payload and always said "No processes found" | One HTTP layer per API version, each with typed response shapes. Never hand-read `items`/`Items` in a handler. |
| Workflow lookups filtered on a hardcoded process id `89` from someone else's instance | **No hardcoded ids, anywhere.** Resolve projects/processes/workflows from the card or project the call is about. |
| `ownerId` defaulted to a hardcoded `"1504"` | Same rule. Identify the current user via `Context` / `Users/LoggedUser`. |
| Creators posted `Project: { Id: "" }` and `assignedTeams: [{ team: { id: "" } }]` when env vars were unset → opaque 400 | Never send an empty reference. Inherit the project from the parent card; fail **before** posting with an actionable message if nothing resolves. |
| `post()` threw away the response body, so errors were a bare "status: 400" | Every request returns a result carrying `status` and TP's raw error `body`. Every failing tool sets `isError: true`. |
| `get_users` sent no `take`/`skip` and silently stopped at TP's default page of 25 | **Every list is fully paged.** A capped list must say so (`truncated: true`). |
| `effort` wrote the card total, which TP computes from per-role efforts | Effort is written to `RoleEffort`, never to the card's `Effort` field. |
| No way to list who is assigned to a card; TP silently assigned a default Product Owner on creation | A card read always includes its assignments. Creating a card clears TP's default assignments. |
| `instanceof Error` compiled against a result union but was always false at runtime | No `instanceof Error` on API results. Use a discriminated `Result` and narrow on `ok`. |
| Mutation tools had no shared name pattern, so the opencode allowlist had to enumerate each one and new tools were silently filtered out | Tools are grouped by tier prefix (`read_`, `write_`, `delete_`, `admin_`). One permission glob per tier. |
| The domain rules lived in the user's local agent file, so a colleague cloning the repo didn't get them | Domain rules are enforced **in the server** and stated in tool and parameter descriptions. |
| Tests mocked the shape the handler expected instead of the shape the client returned | Contract tests drive the real client through the handler with a stubbed `fetch`. |

## Stack

Rust (edition 2024, stable, 1.89 or newer): `tokio` (current-thread runtime),
`reqwest` with rustls and aws-lc-rs (post-quantum key exchange; static musl builds need `musl-gcc`), `serde_json` (with `preserve_order`, so answers
keep the key order the TypeScript build had), `regex`, `chrono` (today's date for
time records), `base64`, `percent-encoding`, `url`, `unicode-normalization`
(accent-insensitive name matching). The MCP protocol layer is the shared
`mcp-den` crate (library `den`), wired in `src/mcp.rs`. HTML ↔ text for descriptions is a small in-house converter
(`src/format/html.rs`); add a crate only for a concrete need it cannot meet.

The version lives only in `Cargo.toml`. Before every commit run
`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
`cargo test`; `pounce --snapshot` regenerates `src/catalog/snapshot.json` from
`TP_BASE_URL` (read-only).

## Configuration

The variables (`TP_BASE_URL`, `TP_TOKEN`, `TP_DEFAULT_PROJECT_ID`,
`TP_DEFAULT_TEAM_ID`, `POUNCE_TOOLSETS`) are documented for users in README.md
"Setup"; `src/config.rs` validates them. That is the complete list: anything
else must be resolved from the API. Fail at startup with one message listing
every problem. The token is sent as `access_token`; **redact it from every log
line and every tool result**.

### Toolsets

Every listed tool costs the client context on every request, so tools are
registered per toolset (`src/tools/mod.rs`): `cards` (layer 2 plus
`read_history`, `read_changes` and `write_attachment`, 35 tools), `raw` (the rest of layer 1,
18), `admin` (the `admin_` tier, 6). Only `cards` is registered unless
`POUNCE_TOOLSETS` names others (`Config::exposed_toolsets`). A card tool's error
may point to a raw tool; say "(raw toolset)" there, since it may not be registered.

## Architecture

```
src/
  main.rs              flags (--version, --help, --snapshot), config, context, stdio loop
  mcp.rs               den wiring: `Pounce` implements `den::Handler` (each call runs `tools::call`, which takes the per-card lock and the task-local dry-run recorder inside den's per-call task); den serves both protocol eras, cancellation and panic safety
  schema.rs            parameter definitions → published JSON schema + argument validation
  config.rs            env loading + validation
  replay.rs            (test) replays tests/golden/transcripts against the tools
  live.rs              (test, ignored) read-only checks against TP_BASE_URL
  http/
    mod.rs             the one request function: token, Accept, redacted stderr log,
                       Res<T> = Result<T, TpErr>; the Transport trait tests replace
    v1.rs              REST v1: get / list (auto-paging) / create / update / bulk / delete / collection remove
    v2.rs              REST v2 and history v2 queries (read-only, auto-paging)
    redact.rs          token redaction
    dry_run.rs         dryRun: records POST/DELETE instead of sending (task-local)
  catalog/
    loader.rs          index scan, JSON/XML /meta, history probing
    mod.rs             lookups, suggestions, lazy Provider with snapshot fallback
    types.rs
    snapshot.rs        capture for --snapshot
    snapshot.json      committed baseline catalog (regenerate with pounce --snapshot)
  resolve/             name → id: directory (users, roles, teams, projects, states,
                       custom fields; cached), matching (never-guess rules), card (id → type/project)
  domain/              the Targetprocess rules: cards (read_card include/shape, parent
                       chain), parent (side-effect snapshots), assignments, efforts,
                       custom_fields, create (parent links), time
  format/              dates, html (HTML ↔ text), shape (response shaping)
  tools/
    mod.rs             toolsets, tier check, MCP annotations, compact tools/list, call
    context.rs, respond.rs, params.rs (shared parameters), dry_run.rs (dryRun answers)
    generic/           layer 1: read, write (+ admin), extras (v2, history, storage,
                       attachments, undelete), validate (catalog payload checks), policy (admin gating)
    workflow/          layer 2: read, write, delete, common
tests/golden/          tools.json (the released tools/list) and transcripts/ (recorded
                       tool calls with their requests and answers)
```

### HTTP layer

- A single request function per API version. All tool code goes through it.
- Returns `Result<T>`, never throws for HTTP errors, never returns a bare `Error`.
- `list()` pages with `take`/`skip` until `Next` is absent. TP's default page is
  25 and its maximum is 1000 (a larger `take` is silently treated as 1000), so
  page with `take=1000`. Inner collections in `include` are capped separately:
  pass `innerTake`. A hard total cap (e.g. 5000) is reported as
  `truncated: true`, never silently.
- JSON in and out (`format=json`). v1 dates arrive as `/Date(ms+offset)/` —
  convert to ISO 8601 in `format/`, **keeping the offset** (`…+02:00`): release,
  iteration and time dates are stored as local midnight (**live**), and a UTC
  rendering would show the previous day. v2 accepts `isoDate`, uses camelCase, and
  **omits null fields** — absence means null.
- On writes, shape the response with `resultFormat=json` and `resultInclude`, so
  the read-back needs no extra request when the response is enough.
- v1 and v2 filter syntax differ (`eq` vs `==`/`=`); v1 `where` does not support
  `or`. Never share filter strings between the two clients.
- v1 sorts with `orderBy=Field` or `orderByDesc=Field`; `orderBy=Field desc` is a
  400 "Error during parameters parsing" (**live**).
- Send **both** `format=json` and `Accept: application/json` (**live**). With only
  `format=json`, errors come back as XML; with only the header, `/meta` comes
  back as XML. With both, errors are JSON `{Status, Message, Details, ErrorId}`.
  Summaries use `Message`; the raw body is always kept.
- **curl note for manual probing:** pass `-g`. `[...]` in `include` and `{...}` in
  `select` are curl glob patterns and silently mangle the request otherwise.
- Idempotent GETs are retried twice on 429/502/503/504 and dropped connections
  (never on timeouts; `Retry-After` honoured up to 10 s); POST and DELETE are
  never retried, and the catalog loader leaves retrying to this layer. 401, 403,
  429 and 5xx messages carry a hint (`status_hint`). v1 lists are deduplicated
  by `Id` across pages.
- Log method + redacted URL to stderr (from a separate thread: a full pipe
  drops lines instead of stalling). stdout belongs to the MCP transport.

### Layer 1 — generic, catalog-driven tools (full coverage)

The catalog is read from the user's own instance **lazily**: nothing at
startup, then `/api/v1/Index/meta` and each `/api/v1/{Resource}/meta` the first
time a tool asks for that resource (`ctx.catalog.get(&Request::Names(…))`;
`Request::All` for `read_meta` without a resource). Loads are single-flight and
kept for the life
of the process; a failed one is not kept, so the next call retries, and
`snapshot.json` stands in meanwhile for reads; raw writes refuse to run on it
(`Provider::get_for_write`). A tool must request every resource it
looks up (`find`/`resource`); `member()` on a resource it already holds needs
nothing more, and `catalogForBody` loads the types nested in a payload. The
acceptance test runs once on the real lazy catalog to catch a missed request.
Each entry records the resource name, plural path, `CanCreate` / `CanUpdate` /
`CanDelete`, every field with `CanSet` / `IsRequired` / type, and every
collection with `CanAdd` / `CanRemove`.

Four confirmed quirks the loader must handle:

- **The index is not usable as plain JSON.** `/api/v1/Index/meta` repeats the
  key `"ResourceMetadataDescription"` once per resource, so a JSON parser keeps
  only the last one. Scan the raw text for every occurrence instead.
- **The index is incomplete.** History resources and `GeneralConversions` answer
  `/meta` but are not listed (56 on our instance). `{X}Histories`,
  `{X}SimpleHistories` (for every listed `X`) and `GeneralConversions` are
  probed when asked for, and all of them by a full load.
- **An index entry can be broken.** `SickLeave` is listed on our instance but its
  `/meta` and its collection both return 404. Record such entries as
  unavailable; never fail over one resource.
- **Some `/meta` is XML only.** `Context/meta` answers XML even with
  `format=json` and `Accept: application/json` (**live**, TP 2609); on TP 2611
  it is an HTML page instead, and its snapshot entry is the expected source.
  The loader parses JSON and XML.

Generic tools validate every call against the catalog **before** sending it:
unknown resource, unsupported operation, unknown field, or non-settable field is
rejected with a message listing the valid options.

| Tool | Operation |
|---|---|
| `read_meta` | Describe a resource: operations, fields, collections |
| `read_get` | GET one entity by resource + id, with `include` |
| `read_query` | GET a collection with `where`, `include`, `orderBy`, fully paged |
| `read_collection` | GET a sub-collection, e.g. `UserStories/{id}/Tasks` |
| `read_v2_query` | v2 query (`select`, `where`, aggregations) |
| `read_history` | Simple or full change history of any entity; the resource is resolved from the id when omitted, so it also serves cards (see "Confirmed API surface"). Registered in the `cards` toolset |
| `read_context` | `Context` for given entity/project/team ids: processes, practices, terms, custom field definitions |
| `read_conversions` | `GeneralConversions`: an entity's id before or after a type conversion |
| `read_deleted` | Deleted projects/users via v2 `includeDeleted=true` |
| `read_storage` | RESTful storage groups, storages, and queries (views/boards live here) |
| `write_create` | POST a new entity (resources with `CanCreate`), optionally with nested children |
| `write_update` | POST an update to an existing entity (`CanUpdate`) |
| `write_bulk` | Create or update up to 500 entities of one resource in one call |
| `write_collection_add` | Add an item to a collection with `CanAdd` |
| `write_storage` | Create/merge a storage entry (merge semantics, see below) |
| `write_attachment` | Upload files to an entity via `UploadFile.ashx`. Registered in the `cards` toolset |
| `delete_entity` | DELETE an entity (`CanDelete`) |
| `delete_bulk` | Delete up to 500 entities of one resource by id |
| `delete_collection_remove` | Remove items from a collection with `CanRemove` |
| `delete_storage` | Delete a storage entry |
| `admin_create` | POST a new configuration/administration entity (list below) |
| `admin_update` | Update a configuration/administration entity |
| `admin_delete` | Delete a configuration/administration entity |
| `admin_collection_add`, `admin_collection_remove` | Collection add/remove on a configuration/administration entity (e.g. Team `TeamMembers`) |
| `admin_undelete` | Restore deleted entities (administrator token required) |

Configuration and administration resources go through `admin_create`,
`admin_update`, `admin_delete` instead, and the generic write/delete tools
(including bulk and collection tools) refuse them: `CustomRule`, `CustomField`, `EntityPermission`, `EntityState`,
`GlobalSettings`, `Priority`, `Process`, `Program`, `Project`, `ProjectMember`,
`RequestType`, `Role`, `RoleEntityType`, `RoleEntityTypeProcessSetting`,
`Severity`, `Team`, `TeamMember`, `TeamProject`, `Term`, `User`, `Workflow`.
Review this list against real usage rather than treating it as final.

Layer 1 is how "no missing features" is guaranteed: any resource the instance
reports is reachable, including ones added by a future TP version.

### Layer 2 — curated workflow tools

These encode how the team actually works, accept names instead of ids, and apply
the domain rules. Prefer them; layer 1 is the escape hatch.

**Read**

| Tool | Notes |
|---|---|
| `read_card` | Any card by id: type, name, state, project, parent chain, teams with team states, **assignments**, **role efforts**, effort totals, release/iteration, custom fields, tags, counts. Description as plain text. |
| `read_search` | Cards by text, type, state, project, assignee, tag |
| `read_my_work` | Cards assigned to the current user, by state |
| `read_states` | States available to a card (or project + entity type), including team sub-workflow states flagged `isTeamWorkflow` |
| `read_people` | Users by name/login/email, fully paged; ambiguous matches listed, never guessed |
| `read_teams`, `read_roles`, `read_projects`, `read_releases`, `read_iterations` | Reference data |
| `read_custom_field_options` | Custom fields of a card's type (or project + type) with their allowed dropdown values |
| `read_comments`, `read_relations`, `read_times`, `read_attachments` | Per card (history: layer 1 `read_history`) |
| `read_test_plan` | Test plan with its test cases and steps; test runs |
| `read_changes` | What changed in a window (history rows, comments, time), grouped by person or card, merged and summarised, paged, text; time from `Times` and `TimeRecord` (`domain/changes.rs`, `workflow/changes.rs`) |

**Write**

| Tool | Notes |
|---|---|
| `write_create_card` | Any card type with parent, title, description, state, teams, assignees, role efforts, tags, custom fields. Applies the creation rules below. |
| `write_update_card` | Title, description, tags (set or add/remove), release, iteration, team iteration, parent, other settable fields |
| `write_set_state` | By state name or id; resolves against the card's own workflow; reports parent side effects |
| `write_assign` | User + role by name or id; `exclusive: true` removes others in that role only when explicitly asked |
| `write_unassign` | One exact assignment |
| `write_set_role_effort` | One or more roles on a card; reports rollup side effects |
| `write_set_custom_fields` | Validates dropdown values against `read_custom_field_options` before writing |
| `write_team` | Add or remove a team on a card |
| `write_comment`, `write_relate`, `write_follow` | Attachments: layer 1 `write_attachment` |
| `write_log_time`, `read_times` | `Time` entries where the card's process has the "Time Tracking" practice; otherwise a `TimeRecord` type when the instance has one with an "Hours" field (no role, no remaining time); otherwise a clear error |
| `write_test_cases` | Create test cases with steps under a test plan |
| `write_test_run` | Record a test plan run and per-test-case results |

The `delete_` tier adds only what layer 1 `delete_entity` cannot express:
`delete_card` (card by id alone, type resolved, parent side effects reported;
a card with child cards needs `withChildren: true`; what counts as a child
depends on the type: a story's tasks and bugs, a feature's stories, an epic's
features, a test plan's test cases, but never a test case's linked stories;
Targetprocess deletes some children and detaches others, and the answer lists
each as `deleted` or `kept`) and `delete_relation` (by the
two related card ids). Comments, times and other plain entities are deleted with
`delete_entity`.

The `fields` escape hatch of `write_create_card` / `write_update_card` refuses
fields a rule applies to (`Effort`, `Assignments`, `AssignedTeams`,
`RoleEfforts`, `CustomFields`, `EntityState`, `Project`, parent references,
tags, ...) and names the dedicated argument or tool instead. `write_attachment`
takes base64 content only; pounce never reads local files for upload.

## Domain rules (enforced in code)

1. **Effort belongs to a role.** A card's `Effort` is the total TP computes from
   its `RoleEffort` rows. `write_set_role_effort` writes the rows. Nothing writes
   the card `Effort` field except `write_update` on explicit request. If no role
   is named, the tool errors and asks for one.
2. **Task efforts roll up.** TP recomputes the parent story's role efforts when
   a task's role effort changes (**live**: story Developer 8 → 7 → 5 as its task
   went 1h → 3h, story total unchanged). Writing a task's effort must report the
   parent's before/after values rather than claiming the story estimate was
   kept. Totals are recomputed a few seconds after a write (**live**), so totals
   read right after it can lag; say so.
3. **Default assignments are cleared on creation.** After creating a card, read
   its assignments, remove those TP added by default, then add the requested
   people. TP can add a default **after** the first check (**live**: a bug got its
   default Product Owner a moment later), so look again after a short pause
   (`settle_delays_ms`) and remove late ones too (`late: true`). Report what was
   removed. On pre-existing cards, never remove anyone unless explicitly asked.
4. **Parent state can move.** Moving a child task out of its initial state can
   advance the parent story. `write_set_state` and `write_create_card` read the
   parent's state before and after, and report any change.
5. **Projects are inherited.** Task ← user story, story ← feature, feature ←
   epic, bug ← the card it is raised from, test case ← test plan, test plan ← the
   card it covers. Fallback to `TP_DEFAULT_PROJECT_ID`; otherwise fail before
   posting.
6. **Resolve names; never guess.** Users, roles, teams, states, projects and
   custom field options accept names. Zero matches → error with suggestions.
   Several matches → error listing all candidates with ids. An exact name wins
   over partial matches. In writes a single partial match counts only when
   every word of the input starts a word of the name (`Partial::WordPrefix`:
   "Ann" is not "Joanna"); reads accept any substring (`Partial::Loose`).
   Letters with no accent form (`ł`, `ø`, `ß`...) are folded by `norm`; an exact hit on an inactive person or team is refused
   for new assignments but accepted for reads and removals.
7. **Verify writes.** Every workflow write reads the entity back and reports any
   requested value that did not persist.
8. **Writes to one card are sequential.** TP recomputes derived fields on every
   write; parallel writes to one card can lose updates. `tools::call` takes a
   per-card lock (`Ctx::lock_cards`) from the card parameters listed in
   `card_params`: a new write tool that names a card must be added there.
9. **Collection writes append.** Posting `Assignments`, `AssignedTeams` or
   `TagObjects` adds to what is there. Anything that means "set" or "only" must
   delete the existing items first, and say what it removed.
10. **Say what is known.** If a read-back or a parent read fails, report a
    warning (or `unknown`) instead of a verdict. If a multi-step write fails
    partway, list what was already done. A write with no response (timeout) has
    an unknown outcome: say so rather than implying nothing happened.
11. **Dry run holds writes back in one place.** Every card write and delete tool
    takes `dryRun: true` (added to the cards toolset's `write_`/`delete_` tools in
    `tools::group`, not per tool). `tools::call` runs the handler inside
    `http::dry_run::record`; `Http::request` records each POST/DELETE there and
    answers with an echo instead of sending it, GETs go out. `resolve` notes each
    name it resolves. Nothing in a handler may bypass `Http::request` or spawn a
    task (the recorder is task-local). The replay test sends every recorded write
    call as a dry run and fails if a write reaches the transport.

## Tool conventions

- Register tools **without** a `pounce_` prefix. opencode prefixes tools with the
  server's config key (`pounce`), so `read_card` is exposed as
  `pounce_read_card`. A built-in prefix would produce `pounce_pounce_read_card`.
- Tier prefixes are the permission contract:
  ```yaml
  pounce_read_*: allow
  pounce_write_*: ask
  pounce_delete_*: ask
  pounce_admin_*: deny
  ```
  The current token user is not an administrator, so `admin_` tools will get
  403 from Targetprocess regardless.
  Never put a mutation in `read_`.
- Every id parameter is validated as `^\d+$`; its published JSON schema stays
  `{"type":"number"}` (numeric strings are converted first) because it repeats
  in most tools. Name-or-id parameters (`nameOrId`) publish `{"type":"string"}`
  for the same reason: numbers are converted to strings, and the resolvers read
  a digits-only string as an id.
- `src/tools/mod.rs` (`list`) builds `tools/list` from `src/schema.rs`: no
  `$schema`, `execution` or default-only keywords. Every tool is annotated:
  reads `readOnlyHint`, nothing `openWorldHint`, `destructiveHint` on the
  `delete_` tier and on the writes that remove or replace data (`DESTRUCTIVE`
  in `src/tools/mod.rs`), `idempotentHint` on `IDEMPOTENT` ones.
  `tests/golden/tools.json` pins the result. Measure `tools/list`
  (DEVELOPMENT.md) after changing descriptions or schemas.
- Keep tool descriptions to one short sentence (about 120 characters): MCP
  clients list them on every request and some cut them at 200. Rules that matter
  before a call go in the parameter they concern (e.g. `exclusive` on
  `write_assign`); side effects are reported in results.
- A success answer over 100 KB is cut by `respond::cap_response`: a list loses its
  tail (`truncated`, `truncatedBy: "bytes"`, `shown`), anything else becomes a `preview`.
- Responses are compact JSON with ids and names; workflow results omit empty and
  null fields (raw tools return Targetprocess's payload as is). HTML descriptions
  are returned as text; write results do not echo a description the caller just
  sent (it is verified instead). Errors: `isError: true`, a one-line summary,
  then `status` and `body`.

## Testing

- **Unit tests** sit next to the code (`#[cfg(test)]` modules; the HTTP layer's in
  `src/http/tests.rs`). `cargo test` runs them with no network.
- **Replay** (`src/replay.rs`): `tests/golden/transcripts/*.json` were recorded
  from the TypeScript build's contract tests (stubbed fetch, the stateful fake
  Targetprocess that adds default assignments, rolls task effort up and moves
  stories, fixed clock). They hold every tool call, each request it sent with the
  answer, and the result; the Rust build must send the same requests (any order
  within a call) and give the same answers. They cover payloads (no empty
  references, no unrequested fields), the acceptance batch on the lazy catalog,
  and catalog coverage (every resource × operation and every addable/removable
  collection in `snapshot.json` reachable through a layer 1 tool). A deliberate
  behaviour change edits the affected entries by hand and says why in the commit.
- **Golden tools/list**: `lists_the_released_tools` compares `tools/list` with
  `tests/golden/tools.json`.
- **Live tests** (`src/live.rs`) are read-only and ignored by default:
  `cargo test --bin pounce live:: -- --ignored --test-threads=1` with
  `TP_BASE_URL`/`TP_TOKEN`. The TypeScript write acceptance run is not ported (no
  test account).
- When fixing a bug, first write a test that fails against the old code.

## Confirmed API surface

Researched on 2026-09-23 from the official docs (IBM Docs, Targetprocess Developer
Hub: `https://www.ibm.com/docs/en/SSNFIB/targetprocess/dev-hub/<page>.html`) and
verified against our instance `https://mamami.tpondemand.com`, Targetprocess
**2609.2.0.3492**, Pro edition. Live checks were read-only GETs, plus one no-op
bulk POST with an empty array (created nothing). The token user (2286) is **not an
administrator**.

Evidence key: **live** = verified on our instance; **docs** = documented, not
exercised live because it writes data. Verify every **docs** row against a test
card (the live acceptance run) before relying on it.

### Resources

Our instance exposes **89 resources** in `/api/v1/Index/meta` (78 full CRUD, 3
update + delete, 2 update only, 5 read only, 1 broken), plus **56 unlisted
resources** found by probing every `{X}Histories`/`{X}SimpleHistories` and
`GeneralConversions`, and **1054 collections**, 543 of them addable/removable.
`src/catalog/snapshot.json` holds the full per-resource catalog (fields,
references, collections with their flags); `read_meta` shows it, and
`src/catalog/mod.rs` (`snapshot_matches_the_researched_baseline_of_our_instance`) pins these counts.

Compared with the public demo instance (`md5.tpondemand.com`, 69 resources),
ours has 21 extra **Extendable Domain** types (AcceptanceCriterion, ActionItem,
ActionItemFeedback, DayPeriod, Feedback, IterationGoal, Location, MonthPeriod,
Overtime, PublicHoliday, PublicHolidayLocation, QuarterPeriod, Rate,
Retrospective, SickLeave, TimeRecord, Timesheet, UserRate, Vacation, WeekPeriod,
YearPeriod) and lacks `AgileReleaseTrain`. This is why the catalog must be read
from the instance, never hardcoded.

### Operations

| Capability | How | Evidence |
|---|---|---|
| Auth | `access_token=<PAT>` query parameter. Alternatives: `apptio-opentoken` header, service `token`, Basic. Never call `GET /api/v1/Authentication` — it returns a service token | docs; PAT **live** |
| Current user | `GET /api/v1/Users/LoggedUser` | **live** |
| Where literals | Strings in v1 `where` are escaped with a backslash: `'it\'s'`; `''` is a 400 | **live** |
| Tag filter | `TagObjects.Name eq 'x'` matches a tag exactly (case-insensitive) | **live** |
| Assignee filter | `AssignedUser.Id eq N` on Assignables; `Assignments.GeneralUser.Id eq N` does not filter reliably | **live** |
| Context | `GET /api/v1/Context` with `?ids=`, `?projectIds=&teamIds=`, `?acid=`: processes, practices (e.g. `IsStoryEffortEqualsSumTasksEffort`), terms, custom field definitions. No partial get. Read-only in practice despite its meta | **live** + docs |
| Read one / list | `GET /api/v1/{Plural}/{id}`, `GET /api/v1/{Plural}` with `where`, `include`, `exclude`, `append` (e.g. `[Tasks-Count]`), `orderBy`, `take` ≤ 1000, `skip`, `innerTake` | **live** |
| Inner collection | `GET /api/v1/{Plural}/{id}/{Collection}`. You cannot POST into an inner collection URL; create the child on its own collection with a reference to the parent | docs |
| v2 query | `GET /api/v2/{Entity}` (singular) with `select`, `where`, `result` (aggregations), `orderBy`, `take`, `skip`, `filter` (board DSL), `isoDate`. Read-only. Without `isoDate=true` dates are `/Date(...)/` | **live** + docs |
| Create | `POST /api/v1/{Plural}` without `Id` → 201 | docs; used by old server |
| Update | `POST /api/v1/{Plural}` or `/{Plural}/{id}` **with** `Id` → 200. Posting an `Id` to create performs an update | docs |
| Nested create | e.g. story with `"Tasks":{"Items":[...]}` in one POST | docs |
| Set collections | `"Assignments"`, `"AssignedTeams"`, `"RoleEfforts"` as `{"Items":[...]}` on the card POST. **POST appends; to replace, DELETE the existing items first** | docs |
| Tags | `"Tags":"a,b"` replaces all tags; `"TagObjects":[{"Name":...}]` or `[{"Id":...}]` adds | docs |
| Rich text | Descriptions and comments are HTML by default; Markdown is stored as text starting with `<!--markdown-->` (**live**: stored byte for byte; the instance has Markdown descriptions and comments written in the UI). `text_to_html(text, format)` adds the marker for `format: "markdown"`; `html_to_text` reads HTML back as light Markdown and returns Markdown unchanged | **live** |
| Custom fields | By name (`"MyField": value`) or `"CustomFields":[{"Name","Value"}]`; entity-type fields take `{"Id","Kind"}`. System fields (`IsSystem`, e.g. "Total Hours") are refused with a 400 that fails the **whole** write, so pounce refuses them before sending | `CustomFields` array **live**; entity form docs |
| Time tracking | `POST /api/v1/Times` answers 400 "Time is not available for current process" where the process lacks the "Time Tracking" practice (`Processes/{id}?include=[Practices[Name]]`; **live**, process 13). Our instance tracks time in a custom `TimeRecord` type instead: custom fields "Hours" (number, required) and "Date", references `ConnectedUser` and `Task`/`UserStory`/`Bug`/…; an automation renames records ("<card> / <person> / <hours>h") and fills day/week/month periods. `CustomFields.Date gte '…'` filters server-side. `write_log_time`/`read_times` pick `Time` or `TimeRecord` per process (`src/domain/time.rs`) | **live** |
| Response shaping on write | `resultFormat`, `resultInclude`, `resultExclude`, `resultAppend` | docs |
| Bulk create/update | `POST /api/v1/{Plural}/bulk` with an array, **≤ 500 items** | route **live** (400 on `[]`), docs |
| Delete | `DELETE /api/v1/{Plural}/{id}` → 200, 404 if missing | docs; used by old server |
| Bulk delete | `DELETE /api/v1/{Plural}/bulk` with `[{"Id":..}]`; by id only | docs |
| Remove from collection | `DELETE /api/v1/{Plural}/{id}/{Collection}/{childId}`, one per child. The documented `?childrenIds=1,2` form answers **500** (**live**) | **live** |
| Upload attachment | `POST /UploadFile.ashx`, multipart, fields `generalId` + one or more `file`; works with an access token | **live** |
| Download attachment | `GET /Attachment.aspx?AttachmentID={id}` needs Basic or cookie auth. **With a PAT it returns an HTML error page, not the file** | **live** (limitation confirmed) |
| History (simple) | `/api/v1/{Plural}/{id}/History`, `{Entity}SimpleHistories` (v1 and v2). Only records state/effort/release/iteration changes | **live** |
| History (full) | `{Entity}Histories` (v1/v2) and `/api/history/v2/{Entity}`, with `IsChanged{Field}` flags and a `Changes` list (**only returned when explicitly included**; use the flags); also for Extendable Domain types. Filter by `SourceEntityId` (v1) / `sourceEntityId` (history v2); there is no `UserStory` reference on `UserStoryHistory` | **live** |
| Conversions | `GET /api/v1/GeneralConversions` (`FromGeneralID`, `ActualGeneral`) | **live** |
| Deleted items | `GET /api/v2/projects` or `/users` with `where=(DeleteDate!=null)&includeDeleted=true`. The v2 `next` link **drops** `includeDeleted`: page with your own `skip` and repeat every parameter | **live** |
| Undelete | `POST /api/v1/undelete` `{"Id","EntityType"}` and `/api/v1/undelete/bulk`. **Administrator token required** — ours is not. Comments, milestones and programs cannot be undeleted | docs |
| RESTful storage | `/storage/v1/` groups, `/storage/v1/{Group}` (query with `select`/`where`/`take`/`skip`), `/storage/v1/{Group}/{Key}` GET/POST/DELETE. POST **merges** `publicData`/`userData` (a `null` value deletes a key). Views and boards are stored here (`boards`, `boardGroups`, ...) | groups, group query and entry GET **live**; POST/DELETE docs |
| Direct access permissions | `EntityPermission` CRUD + `/bulk`; feature is off by default | docs |

### Not in scope, with reasons

- **Automation rules, validation rules, mashups, email templates, CSV import**:
  configured in the Targetprocess UI; no documented REST management API.
  Incoming webhooks are per-rule URLs, not a Targetprocess API.
- **WorkSharing API**: only available inside automation-rule JavaScript
  (`context.getService('workSharing/v2')`), not to external REST clients.
- **`/api/login/validate`, `/api/login/ValidateRequester`**: unauthenticated
  username/password checks. They serve no MCP use case and would turn pounce into
  a credential-testing tool. Deliberately excluded.
- **Attachment download**: blocked with PAT auth (above). Add it only if a Basic-auth
  or cookie option is introduced deliberately.

Write shapes inferred from the metadata rather than shown in the docs, and
their live status (test story #36512, 2026-09-23):

- **live:** `POST /api/v1/RoleEfforts/{id}` `{Effort}` (row update);
  `POST /api/v1/TeamAssignments/{id}` `{EntityState}` and
  `DELETE /api/v1/TeamAssignments/{id}`; `POST /api/v1/GeneralFollowers`
  `{General, User}` and `DELETE /api/v1/GeneralFollowers/{id}`;
  `POST /api/v1/Assignments` and `DELETE /api/v1/Assignments/{id}`;
  `"Tags": ""` clearing every tag; `POST /api/v1/{Plural}/bulk` updates; test plan runs
  and `TestCaseRuns` `{Status, Comment}`; `UploadFile.ashx` with an access token.
- **not yet exercised:** `POST /api/v1/RoleEfforts` `{Assignable, Role, Effort}`
  (creating a missing row; cards came with a row per role); `Time.Date` as
  `YYYY-MM-DD` (time tracking is off in our process; `TimeRecord` is used and
  verified live instead); whether deleting a user
  story also deletes its tasks: **yes** (**live**, #36531/#36532 deleted in the
  same millisecond), which is why `delete_card` requires `withChildren: true`.

Unresolved: the docs also show `/api/deletedItems/v1/{projects|users}/{id}/restore`,
but `GET /api/deletedItems/v1/projects` returns 404 on our instance. Prefer
`/api/v1/undelete` and verify either route with an administrator before use.

## Status and remaining work

Done: scaffold, HTTP layer and catalog, layer 1 tools with admin gating,
resolvers, layer 2 read/write/delete tools, v2/history/storage/conversions/
deleted items/attachment upload, README and opencode setup. Independent reviews
of the write paths (twice), the read paths and the infrastructure; their
confirmed findings are fixed with regression tests. The live acceptance run
(test story #36512 under feature #36193, 2026-09-23) exercised every workflow
tool that can act on a story and its children, plus the generic tools; the bugs
it found are fixed. The old fork is retired. 2.0.0 ports the server to Rust: the
replay of the TypeScript build's recorded tests and the golden `tools/list` pass.

Remaining:

1. **No scripted write acceptance.** The TypeScript `acceptance.test.ts` (state,
   assignees, role efforts, BackEnd/FrontEnd, a task and a bug under a story the
   user names) is not ported, for lack of a test account; its recorded run on the
   fake is part of the replay. Check write changes by hand on a test card, and
   confirm the metadata-inferred write shapes listed under "Confirmed API
   surface" there.
2. **Memory:** the README quotes about 7 MB idle (measured, Linux release
   build). The 17 MB "with metadata loaded" in the 2.0.0 changelog entry was
   not measured for pounce; measure against a live instance before quoting it.
