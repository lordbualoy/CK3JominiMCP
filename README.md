# ck3-jomini-mcp

A local, persistent, stdio **Model Context Protocol (MCP)** server that exposes
the [Jomini](https://crates.io/crates/jomini) Crusader Kings III script parser
to coding agents. It lets an agent inspect, search, validate and safely edit
`.txt` script files while preserving comments, whitespace, indentation, field
order, duplicate keys, operators and unknown syntax.

- **Real Jomini parser:** `jomini 0.39.3` with the lossless `syntax` feature.
  Files are never deserialized/reserialized as whole documents. Every edit is
  applied as minimal source `TextEdit`s to the lossless syntax tree/source.
- **Persistent document sessions:** `open_document` keeps source + syntax tree
  in an in-memory cache. Operations work on the open session (including unsaved
  edits) until `save_document` writes to disk.
- **Structured MCP tools:** 41 tools with typed argument schemas and a uniform
  JSON response envelope (`success`, `error_code`, `message`, `document_id`,
  `version`, `path`, `entry_id`, `data`, plus `error` on failure). This
  includes named-root document creation, exact source-range edits, stable
  `{key, occurrence}` selectors, entry copy/replace, batch effect/trigger
  search, entry-level stitching and source/structural diffs.
- **Safe filesystem boundary:** three named roots (`vanilla`, `mod`,
  `modded_vanilla`) are supported alongside legacy `allowed_dirs`. `vanilla` is
  always forced read-only; traversal and symlink escapes are rejected; saves
  use external-change detection, backups and atomic replacement.
- **No implicit writes:** opening, inspecting, searching, validating, preparing,
  previewing and source/entry edits in memory never touch disk. `save_document`
  persists document edits; stitching writes destination files (and manifests)
  with per-file validation and atomic replacement. Shutdown never auto-saves;
  it warns about dirty documents on stderr.
- **Clean stdio protocol boundary:** stdout carries only MCP JSON-RPC frames.
  All logs, help and errors go to stderr.

The parser validates **CK3 script syntax only**. It does not execute scripts,
check gameplay semantics, load game databases or resolve localization.

---

## Contents

1. [Requirements and build](#requirements-and-build)
2. [Running the server](#running-the-server)
3. [MCP client registration](#mcp-client-registration)
4. [Configuration](#configuration)
5. [Cache behaviour and eviction](#cache-behaviour-and-eviction)
6. [Filesystem safety and path policy](#filesystem-safety-and-path-policy)
7. [Document versions and lifecycle](#document-versions-and-lifecycle)
8. [Editing workflow](#editing-workflow)
9. [Saving, backups and conflict handling](#saving-backups-and-conflict-handling)
10. [Response envelope and error codes](#response-envelope-and-error-codes)
11. [Tool reference](#tool-reference)
12. [Session concurrency and shutdown](#session-concurrency-and-shutdown)
13. [Fixtures and tests](#fixtures-and-tests)

---

## Requirements and build

- Rust stable toolchain with Cargo and Edition 2024 support.
- Windows, Linux or macOS. (The repository's tests and examples were developed
  on Windows; paths are handled with the platform separator where needed.)

```sh
cargo build --release
```

The binary is written to:

- Windows: `target\release\ck3-jomini-mcp.exe`
- Linux/macOS: `target/release/ck3-jomini-mcp`

Or run directly from the repository:

```sh
cargo run --release -- --config examples/config.example.json
```

Verify the build and tests:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

### Command-line interface

```text
ck3-jomini-mcp [OPTIONS]

  -c, --config <PATH>   Path to a JSON configuration file
                        (also read from CK3_MCP_CONFIG)
  -q, --quiet           Suppress informational logs on stderr
                        (warnings and errors are still printed)
  -h, --help            Print help to stderr and exit
  -V, --version         Print version to stderr and exit
```

- `--config` takes precedence over `CK3_MCP_CONFIG` when both are present.
- `--help`, `--version` and CLI errors print to **stderr**; stdout remains empty.
- An invalid config path or invalid JSON config exits non-zero and logs to stderr.
- No startup banner is ever written to stdout.

---

## Running the server

The server speaks MCP over stdin/stdout using newline-delimited JSON-RPC frames.
It is intended to be launched by an MCP client, not typed at interactively.

Typical flow from an agent:

1. `open_document` a file inside an allowed root → returns `document_id`
   (for example `doc-1`) and version `1`.
2. Use read-only inspection/search/validation tools with that document or path.
3. To modify a document:
   `prepare_edit` → `preview_edit` → `apply_edit` → `save_document`, or use
   exact byte-range `replace_source_range` / `insert_source_text` /
   `delete_source_range` and `copy_entry` / `replace_entry`.
4. To merge mod entries into the working copy use `stitch_entry` (dry-run
   first) or `stitch_mod_directory`, then inspect with `get_stitch_status`.
5. `close_document` to remove the session from the cache without writing.

Every tool response has the same JSON envelope described in
[Response envelope and error codes](#response-envelope-and-error-codes).

---

## MCP client registration

Ready-to-edit example files are in [`examples/`](examples):

| File | Purpose |
| --- | --- |
| [`examples/config.example.json`](examples/config.example.json) | Full server configuration with one writable mod directory and one read-only vanilla directory |
| [`examples/config.minimal.example.json`](examples/config.minimal.example.json) | Minimal server configuration |
| [`examples/mcp-claude-desktop.example.json`](examples/mcp-claude-desktop.example.json) | Claude Desktop `mcpServers` JSON |
| [`examples/mcp-vscode.example.json`](examples/mcp-vscode.example.json) | VS Code `mcp.json` style JSON |
| [`examples/mcp-generic.example.json`](examples/mcp-generic.example.json) | Generic `command` / `args` / `env` stdio client JSON |
| [`examples/mcp-codex.example.toml`](examples/mcp-codex.example.toml) | Codex CLI/IDE `mcp_servers` TOML |

Replace every placeholder path in the examples with an absolute path on your
machine. Use the built binary (`target/release/ck3-jomini-mcp.exe` on Windows,
`target/release/ck3-jomini-mcp` elsewhere) or `cargo` with `run --release --`.

### Claude Desktop style (`claude_desktop_config.json`)

```json
{
  "mcpServers": {
    "ck3-jomini": {
      "command": "C:/Tools/ck3-jomini-mcp/target/release/ck3-jomini-mcp.exe",
      "args": [
        "--config",
        "C:/Users/YourName/Documents/ck3-mcp-config.json"
      ],
      "env": {}
    }
  }
}
```

### Generic stdio client (`mcp.json`)

```json
{
  "mcpServers": {
    "ck3-jomini": {
      "command": "C:/Tools/ck3-jomini-mcp/target/release/ck3-jomini-mcp.exe",
      "args": [
        "--config",
        "C:/Users/YourName/Documents/ck3-mcp-config.json"
      ],
      "env": {
        "CK3_MCP_MOD_DIRS": "C:/Users/YourName/Documents/Paradox Interactive/Crusader Kings III/mod/my_mod",
        "CK3_MCP_VANILLA_DIR": "C:/Program Files (x86)/Steam/steamapps/common/Crusader Kings III/game"
      }
    }
  }
}
```

### VS Code `mcp.json` style

```json
{
  "servers": {
    "ck3-jomini": {
      "type": "stdio",
      "command": "C:/Tools/ck3-jomini-mcp/target/release/ck3-jomini-mcp.exe",
      "args": [
        "--config",
        "C:/Users/YourName/Documents/ck3-mcp-config.json"
      ],
      "env": {}
    }
  }
}
```

### Codex style (`config.toml`)

```toml
[mcp_servers.ck3-jomini]
command = "C:/Tools/ck3-jomini-mcp/target/release/ck3-jomini-mcp.exe"
args = ["--config", "C:/Users/YourName/Documents/ck3-mcp-config.json"]
```

### Running through Cargo

If you prefer not to reference the built binary directly:

```json
{
  "mcpServers": {
    "ck3-jomini": {
      "command": "cargo",
      "args": [
        "run",
        "--release",
        "--manifest-path",
        "C:/Tools/ck3-jomini-mcp/Cargo.toml",
        "--",
        "--config",
        "C:/Users/YourName/Documents/ck3-mcp-config.json"
      ],
      "env": {}
    }
  }
}
```

Using `--quiet` (`-q`) after `--` suppresses informational stderr logs while
keeping warnings/errors (including dirty-document shutdown warnings).

---

## Configuration

Configuration is a JSON object. All fields are optional and have defaults.
See [`examples/config.example.json`](examples/config.example.json).

```json
{
  "roots": {
    "vanilla": "C:/Program Files (x86)/Steam/steamapps/common/Crusader Kings III/game",
    "mod": "C:/Users/YourName/Documents/Paradox Interactive/Crusader Kings III/mod/my_mod",
    "modded_vanilla": "C:/Users/YourName/Documents/CK3/modded_vanilla"
  },
  "root_mappings": [
    { "from": "vanilla", "to": "mod" },
    { "from": "mod", "to": "modded_vanilla" }
  ],
  "allowed_dirs": [
    {
      "path": "C:/Users/YourName/Documents/Paradox Interactive/Crusader Kings III/mod/my_mod",
      "writable": true,
      "label": "my_mod"
    }
  ],
  "max_open_documents": 32,
  "max_total_cache_bytes": 134217728,
  "idle_expiration_secs": 1800,
  "max_file_size_bytes": 33554432,
  "max_result_limit": 5000,
  "default_extensions": ["txt"]
}
```

| Field | Default | Meaning |
| --- | --- | --- |
| `roots` | `{}` | Named roots (`vanilla`, `mod`, `modded_vanilla`). Each value is either a path string or `{ "path": "...", "read_only": true|false }` (`writable` is accepted as an alias). `vanilla` is **always** read-only, even if configured writable. Named roots are folded into the same root table as `allowed_dirs`. |
| `root_mappings` | `vanilla -> mod`, `mod -> modded_vanilla` | Root-to-root path transfer mappings. Accepts `source_root`/`destination_root` or aliases `from`/`to` and `source`/`destination`; `preserve_relative_paths` defaults to `true`. |
| `allowed_dirs` | `[]` | Legacy allowed filesystem roots. Each entry is `{ "path": "...", "writable": true|false, "label": "..." }`. `writable` defaults to `true`; `read_only` is accepted as an alias; `label` names the root (and a `vanilla` label is forced read-only). |
| `max_open_documents` | `32` | Maximum number of open document sessions in the cache. |
| `max_total_cache_bytes` | `134217728` (128 MiB) | Maximum estimated total memory for cached documents. |
| `idle_expiration_secs` | `1800` (30 minutes) | Idle time after which a **clean** document may be expired. `0` disables idle expiration. |
| `max_file_size_bytes` | `33554432` (32 MiB) | Maximum file size that may be opened/parsed/validated. Larger files fail with `FILE_TOO_LARGE`. |
| `max_result_limit` | `5000` | Upper bound/clamp for caller-supplied result/entry/diagnostic limits. |
| `default_extensions` | `["txt"]` | Extensions used for directory-wide tools (`validate_mod_files`, directory search/reference/usage scans) when `extensions` is not supplied. |

### Environment variables

If no config file is used (or in addition to it), configuration can come from
environment variables:

| Variable | Effect |
| --- | --- |
| `CK3_MCP_CONFIG` | Path to a JSON config file. Used when `--config` is not passed. |
| `CK3_MCP_MOD_DIRS` | Platform-separated list of writable mod directories; label `mod`. A comma-separated fallback is accepted if the platform split yields nothing. |
| `CK3_MCP_ALLOWED_DIRS` | Platform-separated list of writable directories; no label. |
| `CK3_MCP_READONLY_DIRS` | Platform-separated list of read-only directories; label `readonly`. |
| `CK3_MCP_VANILLA_DIR` | Vanilla game directory; label `vanilla`. Always forced read-only. |
| `CK3_MCP_MODDED_VANILLA_DIR` | Working-copy directory; label `modded_vanilla`, writable. |
| `CK3_MCP_ALLOW_VANILLA_WRITE` | Accepted for backwards compatibility but ignored: the `vanilla` root is never writable. |
| `CK3_MCP_MAX_OPEN_DOCUMENTS` | Numeric override (minimum 1). |
| `CK3_MCP_MAX_TOTAL_CACHE_BYTES` | Numeric override (minimum 1). |
| `CK3_MCP_IDLE_EXPIRATION_SECS` | Numeric override (`0` disables). |
| `CK3_MCP_MAX_FILE_SIZE_BYTES` | Numeric override (minimum 1). |
| `CK3_MCP_MAX_RESULT_LIMIT` | Numeric override (minimum 1). |

Path-list variables split on the platform path separator (`;` on Windows,
`:` on Unix). On Windows, backslash paths should be JSON-escaped in JSON files
or use forward slashes; environment variables are plain strings.

### Configuration precedence

1. Config file from `--config <path>`, or `CK3_MCP_CONFIG` if `--config` is
   omitted, or built-in defaults if neither is set.
2. Numeric environment overrides are applied to the loaded/default config.
3. Directory environment variables (`CK3_MCP_ALLOWED_DIRS`,
   `CK3_MCP_MOD_DIRS`, `CK3_MCP_READONLY_DIRS`, `CK3_MCP_VANILLA_DIR`,
   `CK3_MCP_MODDED_VANILLA_DIR`) are appended to `allowed_dirs`.
4. Configured `roots` are normalized into the root table; `vanilla` is never
   writable.
5. If no root is configured, the server's current working directory is added as
   a **writable** root labeled `working_directory`.

All configured roots must exist and be directories when the server starts;
otherwise startup fails with an error on stderr. Keep vanilla/game roots
read-only unless you explicitly need to edit them.

---

## Cache behaviour and eviction

The document cache holds open sessions only. A session owns the source bytes,
the lossless Jomini syntax tree and metadata together, so queries always see a
consistent snapshot. No unsafe self-referential structs are used.

Defaults:

- **Maximum open documents:** 32 (`max_open_documents`)
- **Maximum estimated memory:** 128 MiB (`max_total_cache_bytes`)
- **Idle expiration:** 30 minutes (`idle_expiration_secs`)
- **Maximum individual file size:** 32 MiB (`max_file_size_bytes`)

Behaviour:

- Opening a file that is already open (including via an equivalent/non-normalized
  path for the same canonical file) returns the existing session, preserving its
  `document_id`, `version`, dirty state and pending transactions. `already_open`
  is `true`.
- Document IDs are sequential (`doc-1`, `doc-2`, …). IDs are not reused within a
  server process.
- Cache memory is an estimate: source bytes plus syntax-tree/token overhead. It
  is exposed in `get_document_status.data.cache.estimated_memory_bytes`.
- When the cache is full or over its memory budget:
  - Clean, unlocked sessions are evicted least-recently-used first (by last
    access time, then document ID) until the new document fits.
  - **Dirty sessions are never silently evicted.**
  - If the new document still cannot fit, `open_document` fails with
    `CACHE_CAPACITY_EXCEEDED`. Error details include the `reason`
    (`max_open_documents`, `max_total_cache_bytes`, or
    `file_exceeds_cache_budget`), request size/limits, current usage and
    `blocking_documents` (including dirty documents preventing eviction).
- Opening/loading a file larger than `max_file_size_bytes` fails with
  `FILE_TOO_LARGE`.
- Clean documents idle longer than `idle_expiration_secs` can be expired by the
  background sweeper. Dirty documents are never idle-expired.
- Closing or expiring a session never writes to disk.
- At shutdown the server does not auto-save anything; it logs a warning for
  every remaining dirty document (see [Shutdown](#session-concurrency-and-shutdown)).

---

## Filesystem safety and path policy

- Every path input is canonicalized and checked against canonicalized roots
  (from `roots` and/or `allowed_dirs`).
- Named-root tools (`open_document` with `root`, `create_document`, entry
  operations, search, stitch and diffs) take a root name plus a relative path.
  Unknown roots return `ROOT_NOT_FOUND`; missing relative files return
  `PATH_NOT_FOUND`; traversal, absolute paths, drive prefixes and symlink
  escapes return `PATH_OUTSIDE_ROOT`. Writes into a read-only root (including
  `vanilla`) return `ROOT_READ_ONLY` on the new tools, while legacy tools keep
  their legacy error codes.
- Legacy absolute-path operations reject paths outside every configured root
  with `PATH_NOT_ALLOWED` and missing files with `FILE_NOT_FOUND`. Legacy
  read-only edits/saves return `READ_ONLY_PATH`.
- Directories/non-regular files passed as file paths return `INVALID_PARAMS`;
  blank inputs return `INVALID_PARAMS`.
- Directory walkers skip symlinks and non-files. Bounded by file size and
  result limits.
- A root configured `writable: false` produces read-only documents. A writable
  root can still be opened per-document read-only with `read_only: true`.
- Read-only documents support all inspection/search/validation/preview tools
  but `prepare_edit`, `apply_edit` and `save_document` fail with `READ_ONLY_PATH`.
- No file is modified during inspection, search, validation, preparation,
  preview, close, reload (read-only read), discard (memory only) or shutdown.

---

## Document versions and lifecycle

- Each opened document starts at **version 1** and `dirty: false`.
- `version` changes on:
  - every successfully applied edit transaction (`apply_edit`),
  - every changed exact source edit (`replace_source_range`,
    `insert_source_text`, `delete_source_range`) and entry copy/replace that
    modifies the destination document,
  - `reload_document`,
  - `discard_changes`.
- `version` does **not** change on `save_document`, `close_document`, previews,
  inspections, searches, validations or read-only queries.
- `dirty` is computed by comparing the current content hash against the last
  synced content hash (opened/reloaded/saved baseline).
- `reload_document` re-reads the on-disk file, replaces in-memory state and
  pending transactions become stale. If the document is dirty it is refused with
  `DOCUMENT_DIRTY` unless `discard_unsaved=true`.
- `discard_changes` restores the last synced source held by the session
  (memory only; disk is untouched), increments version and marks clean. It
  requires `confirm=true` (`CONFIRMATION_REQUIRED` otherwise) and fails with
  `DOCUMENT_NOT_DIRTY` when there is nothing to discard.
- `close_document` removes the session from the cache without writing. Dirty
  documents are refused with `DOCUMENT_DIRTY` unless `discard_unsaved=true`.
- `get_document_status` reports version, dirty/read-only flags, hashes, line and
  byte counts, diagnostics summary, applied edit count, pending transactions,
  timestamps and cache configuration/usage.

### Edit transactions and staleness

`prepare_edit` compiles operations against the **current** version and content
hash into a pending transaction (`tx-1`, `tx-2`, …) without mutating the
document. Its result includes `transaction_id`, `base_version`, proposed hash,
operation count, changed/no-op flag, proposed diagnostics and whether the
transaction introduces new syntax errors.

- A transaction is applyable only while the document is still at its
  `base_version` and content hash.
- Applying/reloading/discarding changes the version, making other prepared
  transactions stale.
- Applying a transaction marks it `applied` with `applied_version`.
  Re-applying it fails as stale with reason `already_applied`.
- Transactions prepared against an older version fail stale with reason
  `version_changed`; a changed content hash at the same version is reported as
  `content_changed`.
- Stale transactions are rejected by `preview_edit` and `apply_edit` with
  `TRANSACTION_STALE` (details include `transaction_id`, `base_version`,
  `current_version`, `reason`). Unknown IDs return `TRANSACTION_NOT_FOUND`.
- Preparing a new transaction prunes stale pending transactions. Up to 128
  pending transactions are retained per document (oldest are dropped if
  exceeded).
- `apply_edit` rejects a transaction that would introduce new syntax errors with
  `SYNTAX_ERROR` and diagnostics details; the document is not changed.
- A successful no-op transaction still increments version and `applied_edits`,
  reports `changed: false`, and leaves `dirty` unchanged (`false` if the source
  matches the synced source).

---

## Editing workflow

Recommended workflow:

1. **`open_document`** — parse the file into a session (version 1).
2. **`prepare_edit`** — submit an ordered array of structured `operations`.
   Each operation sees the result of the previous one. The proposed source is
   parsed and diagnostics are computed. Nothing is mutated.
3. **`preview_edit`** — inspect the unified diff and diagnostics of the proposed
   source. Nothing is mutated.
4. **`apply_edit`** — apply the transaction to the **in-memory** session only.
   Version increments, pending transactions become stale, `dirty` reflects hash
   comparison. **Disk is not touched.**
5. **`save_document`** — write to disk with backups and conflict checks. Only
   then is the change on disk.
6. **`close_document`** — remove the session from cache when finished (optional;
   the server can keep it open for further work).

Never assume a change reached disk until `save_document` returns `success: true`
with `data.saved: true`. Calling `save_document` on a clean document is a
successful no-op:

```json
{
  "saved": false,
  "reason": "no_changes",
  "bytes_written": 0,
  "version": 2,
  "dirty": false
}
```

### `EditOperation` JSON format

Operations are tagged by `"op"` (snake_case). All `block_path` arrays are
**decoded block path segments** from the document root; an empty or omitted
array means the document root. Duplicate/positional segments can be addressed
the same way as entry IDs/block paths (for example `options[1]`, `#2`; `#N` is
a 0-based position among the container's items). `before_key` and `after_key`
are mutually exclusive; if both are set the operation fails with `INVALID_PARAMS`.
Keys are quoted automatically when required by script syntax.

Supported operators for `insert_field` and `insert_block` are `=`, `==`, `?=`,
`!=`, `<`, `<=`, `>`, `>=`; the default is `=`.

#### `insert_field`

Insert a new `key <operator> value` field into `block_path`. By default it is
appended at the end of the block; use `before_key`/`after_key` to position it
relative to an existing field (before the first anchor line, or after the last
anchor line).

```json
{
  "op": "insert_field",
  "block_path": ["example.0001", "immediate"],
  "key": "add_prestige",
  "value": "50",
  "operator": "=",
  "before_key": "add_gold"
}
```

Fields: `block_path?` (default `[]`), `key` (required), `value` (required source
text such as `"25"`, `yes`, `"a string"`, `{ a = 1 }`), `operator?` (default
`=`), `before_key?`, `after_key?`.

#### `remove_field`

Remove a field and its value. When the field occupies its own line(s), the whole
line(s) are removed; otherwise the minimal source range is removed. Duplicate
keys are selected with 0-based `occurrence` (default `0`).

```json
{
  "op": "remove_field",
  "block_path": ["example.0001", "trigger"],
  "key": "age",
  "occurrence": 0
}
```

Fields: `block_path?`, `key` (required), `occurrence?` (default `0`).

#### `replace_value`

Replace an existing field's value while keeping its key, operator and layout.
For a field written without an operator (`key { ... }`), the replacement value
must be a block. Replacing a block value on an operator field with a scalar is
allowed.

```json
{
  "op": "replace_value",
  "block_path": ["example.0001", "trigger"],
  "key": "age",
  "occurrence": 0,
  "value": "18"
}
```

Fields: `block_path?`, `key` (required), `occurrence?` (default `0`), `value`
(required source text).

#### `insert_block`

Insert a new block-valued field `key <operator> { ... }`. `body` is the block's
inner script text, without the outer braces; it is re-indented to the
destination and must itself be valid Jomini syntax. An omitted/empty body
creates `key = { }`. Supports `before_key`/`after_key` placement.

```json
{
  "op": "insert_block",
  "block_path": [],
  "key": "custom_effect_block",
  "body": "add_gold = 10\nadd_prestige = 25",
  "operator": "=",
  "after_key": "namespace"
}
```

Fields: `block_path?`, `key` (required), `body?` (default `""`), `operator?`
(default `=`), `before_key?`, `after_key?`.

#### `replace_block`

Replace the complete contents between the braces of an existing block field,
keeping the field key, operator and braces. If the existing block is unclosed at
EOF, the replacement also adds the closing brace. Replacing a scalar field with
`replace_block` fails with `INVALID_OPERATION` (details include `entry_id`,
`key`, `value_kind: "scalar"`).

```json
{
  "op": "replace_block",
  "block_path": ["example.0001", "trigger"],
  "key": "NOT",
  "occurrence": 0,
  "body": "has_trait = craven"
}
```

Fields: `block_path?`, `key` (required), `occurrence?` (default `0`), `body`
(required inner script text; may be empty).

#### `move_field`

Move an existing field (with its exact source text, re-indented) from
`from_block_path` to `to_block_path`. By default the field is appended to the
destination; use `before_key`/`after_key` there. A field cannot be moved into
itself or one of its descendants (`INVALID_OPERATION`).

```json
{
  "op": "move_field",
  "from_block_path": ["example.0001", "immediate"],
  "key": "add_gold",
  "occurrence": 0,
  "to_block_path": ["example.0001", "trigger"],
  "before_key": "age"
}
```

Fields: `from_block_path?`, `key` (required), `occurrence?` (default `0`),
`to_block_path?`, `before_key?`, `after_key?`.

### Layout preservation

- Line endings are detected and preserved (LF or CRLF).
- Inserted fields/blocks use the detected indentation unit and container closing
  brace indentation; existing surrounding layout is preserved.
- Insertions relative to anchors use the anchor's line(s): `before_key` inserts
  at the start of the first matching anchor's line; `after_key` inserts after
  the last matching anchor's line.
- Unrelated comments, whitespace, duplicate keys, operators and unknown syntax
  stay untouched.

---

## Saving, backups and conflict handling

`save_document` is the **only** tool that writes to disk.

1. **Read-only check:** read-only documents fail with `READ_ONLY_PATH`.
2. **Clean no-op:** if not dirty, return success with `saved: false`,
   `reason: "no_changes"`, `bytes_written: 0`, no backup, version unchanged.
3. **External modification check:** re-read the on-disk file and hash it.
   Compare with the session's last synced hash (from open, reload or last save).
   If the file is missing or differs, abort with `EXTERNAL_MODIFICATION` and
   write nothing. Details include `path`, `expected_hash`, and
   `actual_disk_hash` (`null` if deleted). The disk is never overwritten
   silently.
4. **Backup:** if the target file exists, copy it to a sibling backup named
   `<filename>.bak-YYYYMMDD-HHMMSS` (UTC). If that name already exists, the
   suffix `-1`, `-2`, … is appended (`<filename>.bak-YYYYMMDD-HHMMSS-1`) until
   an unused name is found. The backup is created before modifying the original.
5. **Atomic write:** write the new source to a temporary file in the same
   directory (`.filename.tmp-<pid>-<seq>`), flush and `sync_all`, then re-read
   the destination and re-check its hash one more time immediately before
   renaming. If it changed in the meantime, remove the temp file and return
   `EXTERNAL_MODIFICATION`.
6. **Atomic rename:** rename the temporary file over the destination. On failure
   the temp file is removed and the original is left untouched. Temporary files
   are never left behind after failures.
7. **Session update:** mark the current source/hash as synchronized, set
   `last_saved_at`/`last_synced_at`, mark clean, keep the **same version**, and
   return `saved: true` with `backup_path`, `bytes_written` and `content_hash`.

### Conflict recovery

If `save_document` returns `EXTERNAL_MODIFICATION`:

- Your in-memory edits remain intact and dirty at their current version.
- The disk is unchanged (or still deleted); no backup or temp files are created.
- Choose one of:
  - **Adopt disk content:** `reload_document` with `discard_unsaved=true` (drops
    in-memory edits and increments version), then re-apply edits.
  - **Inspect disk separately:** use `parse_file`, `validate_syntax(path=...)`,
    or search tools on the path without disturbing the session.
  - **Abandon in-memory edits:** `discard_changes(confirm=true)` reverts to the
    last synced source in memory (disk untouched, version increments). Note
    this restores the session baseline, not newly changed external disk
    content; use `reload_document` to adopt disk content.
- If the file was deleted and you want to recreate it, saving is intentionally
  blocked while the baseline says the original file should exist. Reload will
  fail with `FILE_NOT_FOUND`; close the document and reopen it after creating
  the file again.

---

## Response envelope and error codes

Every tool returns MCP `structuredContent` (and mirrors the same JSON as text
content) with this envelope. The fields `success`, `error_code`, `message`,
`document_id`, `version`, `path`, `entry_id` and `data` are always present
(`null` when not applicable). On success `error` is omitted.

Successful response:

```json
{
  "success": true,
  "error_code": null,
  "message": "applied transaction 'tx-1' to document 'doc-1' in memory: version 1 -> 2 (dirty=true); nothing was written to disk, call save_document to persist",
  "document_id": "doc-1",
  "version": 2,
  "path": "C:\\mods\\my_mod\\events\\example_event.txt",
  "entry_id": null,
  "data": {
    "document_id": "doc-1",
    "transaction_id": "tx-1",
    "applied_version": 2,
    "dirty": true,
    "applied_to_disk": false
  }
}
```

Failed response (MCP `isError` is `true`; `data` is `null`):

```json
{
  "success": false,
  "error_code": "EXTERNAL_MODIFICATION",
  "message": "file 'C:\\mods\\my_mod\\events\\example_event.txt' was modified on disk since it was opened; the save was aborted",
  "document_id": "doc-1",
  "version": 2,
  "path": "C:\\mods\\my_mod\\events\\example_event.txt",
  "entry_id": null,
  "data": null,
  "error": {
    "code": "EXTERNAL_MODIFICATION",
    "message": "file 'C:\\mods\\my_mod\\events\\example_event.txt' was modified on disk since it was opened; the save was aborted",
    "details": {
      "path": "C:\\mods\\my_mod\\events\\example_event.txt",
      "expected_hash": "…64 hex chars…",
      "actual_disk_hash": "…64 hex chars…",
      "document_id": "doc-1",
      "version": 2
    }
  }
}
```

Error codes are stable upper-snake-case strings:

| Error code | Typical cause |
| --- | --- |
| `DOCUMENT_NOT_FOUND` | Unknown/closed `document_id`. |
| `DOCUMENT_ALREADY_OPEN` | Defined for already-open document errors (normal reopen reuses the session instead). |
| `DOCUMENT_NOT_OPEN` | New document tools were given a `document_id` that is not open. |
| `DOCUMENT_STALE` | Stitching detected a destination file change between read and atomic write. |
| `DOCUMENT_DIRTY` | Refused reload/close/overwrite/stitch of a dirty document without explicit discard authorization. |
| `DOCUMENT_NOT_DIRTY` | `discard_changes` when there are no unsaved changes. |
| `DOCUMENT_VERSION_CONFLICT` | Version conflict conditions. |
| `EXTERNAL_MODIFICATION` | Disk file changed or was deleted since the session baseline, before or during a legacy save. (Status reports `stale: true`.) |
| `TRANSACTION_NOT_FOUND` | Unknown `transaction_id` for the document. |
| `TRANSACTION_STALE` | Transaction's base version/content no longer matches (`already_applied`, `version_changed`, `content_changed`). |
| `SYNTAX_ERROR` | Applying a transaction that introduces new syntax errors. |
| `PATH_NOT_ALLOWED` | Legacy absolute path outside allowed roots, traversal/symlink escape. |
| `ROOT_NOT_FOUND` | Named root is not configured. |
| `ROOT_READ_ONLY` | New write/edit/copy/stitch tool targeted a read-only root such as `vanilla`. |
| `PATH_OUTSIDE_ROOT` | Root-relative path traverses outside its root, is absolute, uses a drive/stream prefix or symlink escape. |
| `READ_ONLY_PATH` | Legacy edit/apply/save on a read-only root or read-only document. |
| `FILE_NOT_FOUND` | Legacy absolute path is missing. |
| `FILE_ALREADY_EXISTS` | `create_document` (overwrite not set) or other non-overwrite creation hit an existing file. |
| `PARSE_ERROR` | A source file cannot be parsed for the requested operation (for example a malformed mod file during directory stitching). |
| `INVALID_SOURCE_RANGE` | Source range has start > end or extends beyond source length, or only one of start/end was supplied. |
| `STALE_SOURCE_RANGE` | Expected document `version` does not match the current version for a range read/edit. |
| `ENTRY_AMBIGUOUS` | Duplicate top-level key selected without `occurrence`; details include `candidates`. |
| `DUPLICATE_ENTRY` | Entry copy with `destination_behavior: "fail_if_exists"` found the key already present. |
| `DESTINATION_ENTRY_NOT_FOUND` | `replace_entry` destination selector/key does not exist (and no new file was created). |
| `WRITE_FAILED` | Atomic write, parent-directory creation or file creation failed. |
| `VALIDATION_FAILED` | An exact source edit or stitch would introduce new Jomini syntax errors; no change/write occurred. |
| `UNSUPPORTED_FILE_TYPE` | Stitching was requested for a file whose extension is not `.txt`. |
| `STITCH_FAILED` | Stitch could not run (missing mapping/root, unknown/no stitch run). |
| `FILE_TOO_LARGE` | File exceeds `max_file_size_bytes`. |
| `CACHE_CAPACITY_EXCEEDED` | Cache document count/memory budget cannot fit a new document (dirty docs block eviction). |
| `INVALID_PARAMS` | Malformed arguments, empty/missing paths, mutually exclusive options, invalid operator, empty operation list. |
| `INVALID_OPERATION` | Structurally invalid edit (e.g., `replace_block` on scalar, moving a field into itself). |
| `INVALID_KEY` | Invalid key input. |
| `ENTRY_NOT_FOUND` | Unknown entry ID/key for inspection/comparison. |
| `FIELD_NOT_FOUND` | Edit target field/occurrence not found. |
| `PATH_NOT_FOUND` | Legacy block path segment not found; on named-root tools, a missing root-relative source/destination file. |
| `BLOCK_NOT_FOUND` | Target is not a block / block traversal invalid. |
| `CONFIRMATION_REQUIRED` | `discard_changes` without `confirm=true`. |
| `IO_ERROR` | Read/write/I/O failure. |
| `INTERNAL_ERROR` | Internal failure (for example response serialization). |

---

## Tool reference

All tools accept a single JSON `arguments` object. Optional arguments are shown
with `?` and their defaults. Phases:

- **L** = document lifecycle/cache
- **E** = editing workflow
- **I** = inspection
- **P** = parsing/validation
- **S** = syntax-aware search/context

### Document lifecycle tools

#### `open_document` (L)

Open a file into the cache (or return the existing session).

- `path` (string, required): file path inside an allowed root. When `root` is
  supplied this is a forward-slash relative path inside that named root.
- `root?` (string): optional named root (`vanilla`, `mod`, `modded_vanilla`).
- `read_only?` (bool, default `false`): open read-only even in a writable root.

Returns document metadata (`document_id`, `version`, `path`, `size_bytes`,
`line_count`, `read_only`, `writable`, `root`, `root_name`, `root_absolute`,
`relative_path`, `already_open`, `valid`, `parse_status`, `parse_error`,
`content_hash`, `diagnostics`, `diagnostics_summary`, etc.). Opening reports
syntax diagnostics but does not fail on recoverable Jomini syntax errors; check
`valid`/diagnostics. Reopening an open file returns `already_open: true` and
preserves version/edits.

#### `close_document` (L)

Remove a session from the cache without writing to disk.

- `document_id` (string, required)
- `discard_unsaved?` (bool, default `false`): must be `true` to close a dirty
  document; otherwise `DOCUMENT_DIRTY`.

#### `reload_document` (L)

Re-read the file from disk, replace in-memory state, increment version; pending
transactions become stale.

- `document_id` (string, required)
- `discard_unsaved?` (bool, default `false`): must be `true` for a dirty
  document; otherwise `DOCUMENT_DIRTY`.

Returns new version/previous version/content hash/size/line count/diagnostics.

#### `get_document_status` (L)

Full status of an open document: version, dirty/read-only flags, named root and
relative path (`root`, `root_name`, `root_absolute`, `relative_path`), parse
status/error (`parse_status: "ok" | "error"`, `parse_error`/`last_parse_error`),
original vs current source hashes (`original_content_hash` /
`original_source_hash`, `current_hash` / `current_source_hash`), disk staleness
(`stale`, `disk_exists`, `disk_content_hash`, `last_known_disk_hash`), hashes,
timestamps, counts, diagnostics summary, `applied_edits`,
`pending_transactions` (with stale flags/reasons) and `cache` (`CacheStats`).
`dirty` means current in-memory source differs from the last synced source;
`stale` means the disk file no longer matches the last synced source.

- `document_id` (string, required)

#### `discard_changes` (L/E)

Restore the last synced source in memory, increment version and mark clean. Disk
is not touched.

- `document_id` (string, required)
- `confirm?` (bool, default `false`): **must be `true`**; otherwise
  `CONFIRMATION_REQUIRED`.

Fails with `DOCUMENT_NOT_DIRTY` if there are no unsaved changes.

### Editing tools

#### `prepare_edit` (E)

Compile an ordered list of `EditOperation`s into a pending transaction against
the current version. Does not mutate the document or disk.

- `document_id` (string, required)
- `operations` (array of `EditOperation`, required, at least one): see
  [`EditOperation` JSON format](#editoperation-json-format).

Returns `transaction_id`, `base_version`, `proposed_hash`, `operation_count`,
`changed`/`is_noop`, `diagnostics`, `diagnostics_summary`,
`introduces_errors`, etc. Rejects stale/read-only targets appropriately and
prunes stale pending transactions. A prepared transaction that would introduce
syntax errors remains pending for preview/inspection, but `apply_edit` will
reject it.

#### `preview_edit` (E)

Preview a pending transaction against the current state: unified diff,
diagnostics of the proposed source and whether it would introduce syntax errors.
Never mutates memory or disk. Stale transactions fail with
`TRANSACTION_STALE`.

- `document_id` (string, required)
- `transaction_id` (string, required)
- `context_lines?` (number, default `3`, max `20`): diff context lines.

#### `apply_edit` (E)

Apply a pending transaction to the in-memory document only.

- `document_id` (string, required)
- `transaction_id` (string, required)

On success: increments version, records `applied_version`, marks the transaction
applied, makes other pending transactions stale, updates dirty based on content
hash and returns `applied_to_disk: false`. The disk is not written; call
`save_document`. Rejects unknown/stale transactions and transactions that
introduce new syntax errors (`SYNTAX_ERROR` with diagnostic details). A no-op
transaction still increments version/applied edits but reports `changed: false`.

#### `save_document` (E)

Persist the in-memory source to disk with backup and conflict checks.

- `document_id` (string, required)

Returns `saved`, optional `reason: "no_changes"`, `path`, `version`, `dirty`,
`bytes_written`, optional `backup_path`, `content_hash`. Saving a clean document
is a successful no-op (`saved: false`). Saving does not increment version. On
external modification returns `EXTERNAL_MODIFICATION` and writes nothing. See
[Saving, backups and conflict handling](#saving-backups-and-conflict-handling).

### Inspection tools

Entry IDs are rooted strings like `root/example.0001/trigger/age`. Block paths
are arrays of decoded segments, for example `["example.0001", "trigger"]`; an
empty array means the root container. Duplicate keys can be addressed with
`key[occurrence]` notation; `#N` addresses a 0-based positional item in a
container. Source ranges include byte offsets and 1-based line/column values.
Truncation flags indicate when a limit was reached.

#### `inspect_entry` (I)

Inspect one entry by `entry_id`.

- `document_id` (string, required)
- target: `selector?` (`{ "key": "...", "occurrence": 0 }`),
  `entry_id?`, or `path?` (relative from root, slash/dot separated), with
  optional `key_path?` segments. Duplicate keys require `occurrence`; otherwise
  `ENTRY_AMBIGUOUS` with candidates.
- `depth?` (number, default `2`, max `16`): additional block levels of children
  to expand. `0` omits children (`children_truncated` if children exist).
- `include_source?` (bool, default `true`): include exact source text.
- `max_items_per_block?` (number, default `200`, clamped by `max_result_limit`):
  maximum children listed per block.

Returns item details (`item_kind`, `key`, `key_raw`, `operator`, `value_kind`,
value preview/raw, range/source, children and truncation flags) plus
`entry_id`, `parent_entry_id`, `path` and `range`.

#### `inspect_block` (I)

Inspect direct items inside the block at `block_path`.

- `document_id` (string, required)
- `block_path?` (array of strings, default `[]` = root)
- `depth?` (number, default `1`, max `16`): additional block levels expanded per
  item.
- `include_source?` (bool, default `false`)
- `max_items_per_block?` (number, default `200`, clamped)

Returns `entry_id`, canonical `block_path`, range, `closed`, `is_empty`,
`item_count`, `items_truncated`, `items` and optional `header`.

#### `list_fields` (I)

List fields (key/value items) directly inside `block_path` in source order,
preserving duplicate keys and operators.

- `document_id` (string, required)
- `block_path?` (array, default `[]` = root)

Returns `entry_id`, `block_path`, range, `field_count`, total `item_count` and
field summaries.

#### `find_key` (I)

Find fields by key inside a block.

- `document_id` (string, required)
- `key` (string, required)
- `block_path?` (array, default root)
- `recursive?` (bool, default `true`)
- `substring?` (bool, default `false`): substring match instead of exact key.
- `case_sensitive?` (bool, default `true`)
- `max_results?` (number, default `100`, clamped)

Matches are depth-first; each match reports `entry_id`, `parent_entry_id`,
`path`, `key`, `key_raw`, optional operator/value preview, value kind,
`occurrence` and range. `truncated` is true only when matches exceed
`max_results`.

#### `get_source_range` (I)

Return the exact byte/line range of an entry or block, optionally its decoded
source text (capped with `text_truncated` when very large).

- `document_id` (string, required)
- target (at most one): `entry_id?` (string), `block_path?` (array),
  `selector?` (`{ "key": "...", "occurrence": ... }`), or exact `start?` +
  `end?` byte offsets. If none is supplied, the root is used.
  For a nested block path, the range/text is the block container body syntax
  (starts with `{`, not the field key).
- `include_text?` (bool, default `true`)
- `version?` (number): expected document version; mismatch returns
  `STALE_SOURCE_RANGE`. Invalid exact ranges return `INVALID_SOURCE_RANGE`.
  Ambiguous selectors return `ENTRY_AMBIGUOUS` with candidates.

Root returns `entry_id: "root"`, `block_path: []` and the whole source range.

#### `get_file_outline` (I)

Nested outline of top-level blocks/fields up to a depth.

- `document_id` (string, required)
- `max_depth?` (number, default `2`, max `16`): number of expansion levels below
  top-level entries. `0` lists only top-level entries (with
  `children_truncated` where children exist).
- `max_entries?` (number, default `max_result_limit`, clamped): maximum outline
  entries returned; traversal is depth-first.

Returns `entries`, `max_depth`, `max_entries`, `items_visited`, `entries_returned`
and `truncated`.

#### `compare_entries` (I)

Compare two entries, optionally across two open documents. Canonical structural
comparison ignores comments/whitespace; `source_equal` compares raw entry source
byte-for-byte. Top-level field IDs use `key[occurrence]` (for example `x[0]`).
A formatting-only difference can be structurally equal while `source_equal` is
false.

- `document_id` (string, required): document containing `entry_a`.
- `entry_a` (string, required)
- `entry_b` (string, required): resolved in `document_id_b` when supplied,
  otherwise in `document_id`.
- `document_id_b?` (string, optional)
- `max_differences?` (number, default `50`, clamped)
- `include_diff?` (bool, default `true`): include unified source diff.
- `diff_context?` (number, default `3`, max `10`)

Returns `equal`, `source_equal`, locations (document IDs, versions, paths),
`differences` (`path`, `kind`, `a`/`b`), `differences_truncated`, `top_level`
(`only_a`, `only_b`, `changed`, `unchanged`) and diff stats/hunks. Missing
entry in the second document returns `ENTRY_NOT_FOUND` with that document's
metadata. Traversing into a scalar returns `BLOCK_NOT_FOUND`.

### Parsing and validation tools

#### `parse_file` (P)

Read and parse a file directly from disk (never cached, never modified), reporting
content hash, diagnostics, validity and an optional top-level outline.

- `path` (string, required): file inside an allowed root.
- `include_outline?` (bool, default `true`)
- `max_depth?` (number, default `1`, max `16`)
- `max_entries?` (number, default `max_result_limit`, clamped)

Returns `path`, `size_bytes`, `line_count`, `content_hash`, `valid`, `summary`,
`diagnostics` (bounded), `diagnostics_truncated`, `parser`, optional
`closing_edit` and optional `outline`. Reads the on-disk file even if the path
is open in memory.

#### `validate_syntax` (P)

Validate syntax for exactly one source. Specify exactly one of `document_id`
(validates in-memory source, including unsaved edits) or `path` (always reads
on-disk bytes). Supplying both or neither is `INVALID_PARAMS`.

- `document_id?` (string)
- `path?` (string)
- `max_diagnostics?` (number, default `200`, clamped)

Returns source info, `valid` (no error-severity diagnostics), total diagnostic
count, summary counts, bounded diagnostics with truncation flag, `parser` and
optional `closing_edit` (a suggested edit that closes the final unclosed
delimiter).

#### `validate_mod_files` (P)

Validate all matching script files under a directory on disk.

- `directory` (string, required): directory inside an allowed root.
- `recursive?` (bool, default `true`)
- `extensions?` (array of strings, default config `default_extensions` = `["txt"]`)
- `max_files?` (number, default `2000`)
- `max_diagnostics_per_file?` (number, default `20`)
- `include_clean_files?` (bool, default `false`): include files with no
  diagnostics in `files`.

Returns `directory`, `recursive`, `extensions`, `files_scanned`,
`files_with_errors`, `files_with_warnings`, `totals`, `valid` (no syntax errors
and no unreadable files), top-level `truncated` (file walk hit `max_files`),
`duration_ms`, `file_errors` (unreadable/invalid path files encountered) and
`files` (per-file validation with bounded diagnostics and closing edit).
Symlinks are skipped.

### Search and context tools

Scope: provide exactly one of `document_id` (open session including unsaved
in-memory edits), `path` (single file), or `directory` (scan files). When a
searched file is already open, searches use its cached in-memory source and
report `document_id`/`version`; uncached paths omit document metadata. Directory
scans use `extensions` (default config `default_extensions`) and skip symlinks.
Structured search metadata such as `kind`, `path`/`directory`, `document_id`,
`recursive` and `extensions` is flattened at the top level of `data`.

#### `search_script` (S)

Syntax-aware raw text search.

- `query` (string, required)
- scope: `document_id?`, `path?`, or `directory?` (exactly one)
- `recursive?` (bool, default `true`, directory scope)
- `extensions?` (array, default config)
- `case_sensitive?` (bool, default `false`; ASCII case folding)
- `whole_word?` (bool, default `false`)
- `include_comments?` (bool, default `false`): matches inside `#` comments are
  skipped by default.
- `include_strings?` (bool, default `true`): quoted string regions are matched
  by default; set false to skip them.
- `context_lines?` (number, default `1`, max `10`)
- `max_results?` (number, default `100`, clamped)

Returns matches with file path, optional doc metadata, byte offsets, 1-based
line/column and end positions, range, `match_text`, `line_text`, optional
`context_before`/`context_after`, plus `match_count`, `returned`, `truncated`
and file errors. Comments and quoted strings are excluded via syntax token
ranges, so matches do not accidentally hit commented-out script.

#### `find_effect_usage` (S)

Find usages of an effect or scripted effect name where the decoded field key
equals `name`.

- `name` (string, required)
- scope: `document_id?`, `path?`, or `directory?` (exactly one)
- `recursive?` (bool, default `true`)
- `extensions?` (array, default config)
- `include_definitions?` (bool, default `false`): include root-level
  definitions `name = { ... }`.
- `include_non_call_values?` (bool, default `false`): include scalar/other
  values that are not `yes` or blocks.
- `max_results?` (number, default `100`, clamped)
- `context_lines?` (number, default `1`, max `10`)

Call forms reported: `definition` (root-level block definition, only when
included), `yes_value`, `block` (block call), and `non_call_value` (only when
included). Each match reports `usage_kind: "effect"`, `is_definition`,
`call_form`, key/value details, range, line/column and context.

#### `find_trigger_usage` (S)

Same arguments and behaviour as `find_effect_usage`, but for trigger/scripted
trigger names; matches report `usage_kind: "trigger"`.

- `name`, optional scope (`document_id?` / `path?` / `directory?`), `recursive?`,
  `extensions?`, `include_definitions?`, `include_non_call_values?`,
  `max_results?`, `context_lines?` — same defaults as above.

#### `find_entry_references` (S)

Find token references to an entry name, key or string value.

- `name` (string, required)
- scope: `document_id?`, `path?`, or `directory?` (exactly one)
- `recursive?` (bool, default `true`)
- `extensions?` (array, default config)
- `include_keys?` (bool, default `true`): match field keys.
- `include_strings?` (bool, default `true`): match quoted string values.
- `case_sensitive?` (bool, default `true`)
- `substring?` (bool, default `false`): substring match instead of full token;
  by default string values match the full decoded value and token matching is
  exact.
- `exclude_definitions?` (bool, default `false`): exclude root-level block
  definitions of `name`.
- `max_results?` (number, default `100`, clamped)

Matches report `role` (`field_key`, `value`, `bare_value`, `string`),
`token_kind` (`quoted`/`unquoted`), `is_definition` (true for root-level block
field keys), entry/parent IDs, path, optional key, raw text, decoded value,
range and line/column. Quoted keys are matched by decoded value.

#### `get_entry_context` (S)

Rich context for one entry in an open document.

- `document_id` (string, required)
- `entry_id` (string, required; root entry returns `INVALID_PARAMS`)
- `context_lines?` (number, default `3`, max `20`): lines shown before/after the
  entry in `context.text`.
- `sibling_limit?` (number, default `5`, max `50`): maximum siblings listed
  before/after.
- `include_source?` (bool, default `true`): include exact entry source text.

Returns `entry_id`, `parent_entry_id`, `path`, `range`, entry view, `ancestors`
(synthetic `root` followed by parent blocks), `siblings` (`before` and `after`
summaries with `before_truncated`/`after_truncated`), `index_in_parent`,
`sibling_count`, optional `source`/`source_truncated`, and surrounding source
`context` (`start_line`, `end_line`, `text`, `truncated`).

### Named-root, source-editing, entry, search, stitch and diff tools

These 17 tools extend the original 24-tool set. New tools that take an unknown
`document_id` return `DOCUMENT_NOT_OPEN` (legacy tools retain
`DOCUMENT_NOT_FOUND`).

#### `create_document` (L)

Create (or with `overwrite: true`, replace) a file inside a writable named root.

- `root` (string, required): writable named root.
- `path` (string, required): relative path; missing parent directories are
  created inside the root.
- `overwrite?` (bool, default `false`): default rejects existing files with
  `FILE_ALREADY_EXISTS`. An open **dirty** document at that path is never
  overwritten (`DOCUMENT_DIRTY`); an open clean document is refreshed after
  overwrite.
- `initial_content?` (string, default empty; alias `content`).

Returns normal open-document metadata and leaves the new document open.

#### `list_open_documents` (L)

Lists all open documents with `document_id`, root/relative path, version,
dirty, parse status, stale and read-only flags. Takes no arguments.

#### `replace_source_range` / `insert_source_text` / `delete_source_range` (E)

Exact byte-offset source edits applied **in memory** to an open writable
document. Bytes outside `start..end` are copied unchanged (comments, whitespace,
CRLF/LF and encoding bytes are preserved). The proposal is reparsed; introducing
new syntax errors returns `VALIDATION_FAILED` without changing source or
version. Changed edits increment `version`, mark dirty and report
`changed: true` plus the resulting range. No-op edits return `changed: false`
without a version bump. Optional `version` mismatch returns `STALE_SOURCE_RANGE`;
invalid/out-of-bounds ranges return `INVALID_SOURCE_RANGE`; read-only roots
return `ROOT_READ_ONLY`. Save with `save_document`.

- `replace_source_range`: `document_id`, `start`, `end`, `replacement`
  (aliases `text`, `content`), `version?`.
- `insert_source_text`: `document_id`, `offset`, `text` (aliases `content`,
  `replacement`), `version?`.
- `delete_source_range`: `document_id`, `start`, `end`, `version?`.

#### `list_entries` (I)

List every top-level item as a stable selector record: `index`, `entry_id`,
`key`, `key_raw`, `occurrence`, `occurrence_count`, `item_kind`, `value_kind`,
`is_block`, `range`, `start`, `end`.

- `document_id` (string, required)

#### `copy_entry` / `replace_entry` (E)

Copy or replace top-level entries using exact source bytes. Source and
destination can be addressed by named root + relative path (opened/reused in the
cache) or by open document IDs. Destination modifications are made to the open
destination document in memory; call `save_document` to persist. Duplicate keys
always require an explicit occurrence (`ENTRY_AMBIGUOUS` with candidates
otherwise).

- `copy_entry`: `source_root?`/`source_path?` or `source_document_id?`,
  `source_selector`, `destination_root?`/`destination_path?` or
  `destination_document_id?`, `destination_selector?`,
  `destination_behavior?` (`append` default, `replace`, `fail_if_exists` →
  `DUPLICATE_ENTRY`), `create_destination?` (aliases `create_if_missing`,
  `create`; missing destination otherwise `PATH_NOT_FOUND`),
  `destination_initial_content?`.
- `replace_entry`: source fields, `destination_selector` and destination
  fields, `create_destination?`, optional `destination_version?`. A missing
  destination entry returns `DESTINATION_ENTRY_NOT_FOUND` (a brand-new
  destination file created with `create_destination: true` receives the source
  entry). Replacing with identical bytes returns `changed: false`. Read-only
  destinations return `ROOT_READ_ONLY`.

Selectors use `{ "key": "entry", "occurrence": 0 }`; `entry_id` and positional
`index` are also accepted.

#### `search_documents` (S)

Search files across one or more named roots (or a single open document).
Each file is parsed at most once per operation; open documents use their
in-memory (including dirty) source and report `document_id`/`version`/`dirty`.
Results are grouped by file (`files`) and also returned flat (`matches`).

- Scope: `root?`, `roots?`, `document_id?`, `path?`, `glob?`, `extension?`,
  `extensions?`.
- Text search: `query?` (always substring; case-insensitive by default,
  controlled by `case_sensitive?`), `include_comments?` (default `false`),
  `include_strings?` (default `false`).
- Structural filters: `entry_key?`, `key_path?`, `scalar_value?`, plus
  `substring?` (default `false`) for item-value matching.
- Limits/context: `context_lines?`, `max_results?`.

Each match reports containing `top_level_entry`, `entry_id`/`key` where
applicable, byte range, 1-based line/column, `line_text`, `excerpt` and
`match_kind`. `files_scanned`, `files_parsed`, `match_count`, `returned`,
`truncated` and `errors` summarize the run.

#### `find_effect_usages` / `find_trigger_usages` (S)

Batch search for multiple effect or trigger names in one pass over the files.
Each file is parsed at most once per operation and open in-memory documents are
reused. Results are grouped by requested name (`groups`), then by file
(`groups[].files`), and every match reports the containing `top_level_entry`
(entry id, key, occurrence, range), exact byte range, line/column, `line_text`,
`excerpt`/`context`, `is_definition` and `call_form`
(`definition`/`yes_value`/`block`/`non_call_value`).

- `names` (array, required; aliases `effects`/`triggers`,
  `effect_names`/`trigger_names`).
- Scope: `root?`, `roots?`, `path?`, `file_glob?`, `extensions?`.
- Filters: `include_definitions?` (default `false`),
  `include_non_call_values?` (default `false`),
  `context_lines?` (default `1`, max `10`), `max_results?` (per name).
- Unknown names still appear as a group with `match_count: 0`.

#### `stitch_entry` / `stitch_mod_directory` / `get_stitch_status` (E)

Entry-level stitching from the `mod` root into the `modded_vanilla` root using
the configured root mapping (`mod -> modded_vanilla`, preserving relative
paths). Source entry bytes are copied exactly; destination files are validated
after the proposed change and replaced atomically, so each file is transactional
(no partial write on validation failure). Stitching writes destination files
directly (no `.bak` backups) and refreshes open clean destination documents;
open dirty destinations block the file (`DOCUMENT_DIRTY`). Dry-run reports
planned statuses (`would_update` / `would_create`) without writing.

- `stitch_entry`: `mod_path` (relative `.txt` path; aliases `path`,
  `source_path`), `mod_selector` (aliases `selector`, `source_selector`),
  `dry_run?`. If the destination file does not exist, a file containing the
  selected entry is created; otherwise the entry replaces the same
  key/occurrence, or is appended when that occurrence is absent. Repeating is
  idempotent (`unchanged`).
- `stitch_mod_directory`: `dry_run?`, `include_globs?` (default
  `["**/*.txt"]`), `exclude_globs?`, `max_files?`. Mod-only `.txt` files are
  copied whole; existing destinations are merged by key with duplicate keys
  mapped by 0-based occurrence index (existing occurrence replaced, missing
  occurrence appended). Unsupported extensions are recorded as `skipped`
  (`UNSUPPORTED_FILE_TYPE` in the file record/manifest); malformed mod files
  are per-file `error` records and do not abort other files. `max_files`
  truncation is reported in `skipped`.
- `get_stitch_status`: `run_id?`; omit for the most recent run. Returns the
  stored manifest or `STITCH_FAILED` when none exists/is found.

A manifest records `run_id`, `timestamp`/`started_at`/`completed_at`, `status`
(`completed`, `completed_with_errors`, `failed`), `dry_run`, source/destination
roots, `summary` counts, per-file `files` records with
`source_hash`/`destination_hash_before`/`destination_hash_after`, status,
written/created/changed flags, replaced/added/unchanged/ambiguous/error entries,
per-file `ops`, flattened manifest `ops`, and `skipped`/`errors` lists.
Statuses include `updated`, `created`, `unchanged`, `skipped`, `error` (and
`would_update` / `would_create` for dry runs). Up to 50 recent manifests are
retained in memory.

#### `diff_documents` / `diff_entries` (I)

Source and structural diffs between two documents or two top-level entries.

- `diff_documents`: `left_root?`/`left_path?` or `left_document_id?`;
  `right_root?`/`right_path?` or `right_document_id?`; `context_lines?`;
  `max_regions?`. Open documents are compared using their current in-memory
  (including dirty) source. Returns side metadata/hashes, `identical`,
  `unified_diff`, `additions`, `deletions`, `changed_regions` (byte ranges,
  text and overlapping top-level keys) and `regions_truncated`.
- `diff_entries`: same side selection plus `left_selector` and `right_selector`,
  and `max_differences?`. Returns `identical_source`, `identical_structure`
  (canonical comparison ignoring formatting/comments), `top_level` counts,
  `structural_differences`, exact left/right entry source and `unified_diff`.

---

## Session concurrency and shutdown

- Documents are stored in a shared cache; each session has its own read/write
  lock. Read-only inspection/search/validation take shared read access; editing
  takes exclusive write access.
- The global cache registry lock is held only for short map lookups/updates,
  never while parsing files or performing disk I/O. Parsing and file reads happen
  outside the cache lock so one slow document does not block unrelated work.
- Runtime logs prefix levels like `[INFO]`, `[WARN]`, `[ERROR]` on stderr;
  `--quiet` suppresses `[INFO]` only.
- On EOF/client disconnect or shutdown the server **never auto-saves**. It
  collects every dirty document and logs warnings to stderr:

  ```text
  [WARN] ck3-jomini-mcp stopped (… ) with 1 document(s) that have unsaved in-memory changes; nothing was auto-saved:
  [WARN]   doc-1 is dirty at version 2 (… estimated bytes): C:\mods\my_mod\events\example_event.txt
  ```

  On-disk files remain byte-for-byte unchanged unless `save_document` was
  explicitly called and succeeded.
- Malformed JSON lines or malformed requests on stdio do not crash the server
  or poison the connection; subsequent valid requests are still served. Stdout
  only ever carries valid JSON-RPC frames.

---

## Fixtures and tests

Realistic CK3 script fixtures live under [`fixtures/`](fixtures):

| Fixture | Purpose |
| --- | --- |
| `fixtures/events/example_event.txt` | Event with comments, string values, operators (`>=`), nested trigger/immediate/if/options (used by parser, inspector, editor and synchronization tests) |
| `fixtures/scripted_effects.txt` / `fixtures/scripted_triggers.txt` | Scripted effect/trigger definitions and call sites |
| `fixtures/search_sample.txt` | Syntax-aware search/comment/string/reference tests |
| `fixtures/root_definition.txt` | Root-level definitions for reference/usage tests |
| `fixtures/duplicate_keys.txt` | Duplicate keys and occurrence addressing |
| `fixtures/empty_blocks.txt` | Empty and whitespace-only blocks |
| `fixtures/unclosed_block.txt` | Recoverable unclosed block and `closing_edit` validation |
| `fixtures/cp1252.txt` | Windows-1252 byte decoding preservation |
| `fixtures/crlf.txt` | CRLF line-ending preservation |
| `fixtures/mod/events/good_event.txt` | Clean mod event |
| `fixtures/mod/events/bad_event.txt` | Invalid mod event for validation tests |
| `fixtures/mod/common/scripted_effects.txt` | Mod scripted effect |
| `fixtures/mod/events/notes.md` | Non-script file skipped by default extensions/walkers |

Integration tests are split by concern:

- `tests/parser_tests.rs` — lossless parsing, syntax diagnostics, inspection
  primitives, search/reference/context behaviour.
- `tests/inspector_tests.rs` — entry/block inspection, fields, source ranges,
  outlines, canonical comparisons and source diffs.
- `tests/editor_tests.rs` — prepare/preview/apply/save workflow, all six edit
  operations, layout preservation, transactions, read-only enforcement.
- `tests/cache_tests.rs` — open reuse, close/reload/discard, path policy,
  configuration JSON/defaults, file-size limits, writable flags, LRU eviction,
  memory budgets, dirty capacity blocking, idle expiration.
- `tests/root_feature_tests.rs` — named roots/read-only `vanilla`, path safety,
  persistent status/staleness, create/overwrite guards, ambiguity selectors,
  exact source edits, exact entry copy/replace, batch search, stitch
  dry-run/idempotency/manifests, and diffs.
- `tests/synchronization_tests.rs` — external modification/deletion detection,
  backups and collision suffixes, version/transaction staleness, dirty snapshot,
  no auto-save, CLI help/version stderr contract, and an interactive stdio MCP
  smoke test (initialize → tools/list 41 tools → malformed input recovery →
  open/prepare/apply/status → shutdown warning with disk unchanged).

Run everything with:

```sh
cargo test
```

The tests use temporary directories and copy fixtures when mutating; repository
fixtures are not intended to be modified by test runs.
