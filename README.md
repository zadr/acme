# acme

acme is a small coding agent for the command line. It uses Apple Foundation
Models. It runs on a Mac with Apple Intelligence. You do not need an account
or an API key.

acme is a demo. Use it to show agent and LLM tools that do not depend on one
vendor. The on-device model is small, so expect simple answers.

acme has these features:

- Chat in the terminal, or answer one prompt and stop.
- Two models: the on-device model and Private Cloud Compute. acme shows the
  quota of each model.
- Built-in tools: files, shell commands, AGENTS.md, and subagents. You can
  turn off each group.
- A simple permission policy: `bypass`, `trusted`, `allowlist`, or `ask`.
- Subagents with different personas.
- ACP (Agent Client Protocol), so editors can use acme as their agent.
- MCP (Model Context Protocol), to add tools from other servers, and to serve
  the built-in tools to other agents.

## Requirements

- A Mac with Apple silicon.
- macOS 26 or later. Private Cloud Compute needs macOS 27 or later.
- Apple Intelligence turned on (System Settings > Apple Intelligence & Siri).
- Xcode or the Xcode Command Line Tools, with Swift 6 (`swiftc`).
- Rust 1.88 or later (`rustup`). The checks also need the nightly toolchain,
  Kani, and cargo-fuzz.

## Build and install

```sh
git clone git@github.com:zadr/acme.git
cd acme
cargo install --path crates/acme
acme doctor
```

`acme doctor` tells you if the model is ready.

## Use

Start a chat:

```sh
acme
```

Answer one prompt, then stop:

```sh
acme -p "Read src/main.rs and find bugs"
acme Explain what this folder contains
```

In a chat, type these commands:

| Command | What it does |
| --- | --- |
| `/help` | Shows the commands. |
| `/persona NAME` | Changes the persona. Starts a new conversation. |
| `/personas` | Lists the personas. |
| `/tools` | Lists the tools that the model can use. |
| `/mode MODE` | Changes the permission mode. |
| `/model MODEL` | Changes the model. Starts a new conversation. |
| `/quota` | Shows the models, their quota, and the token use of this conversation. |
| `/quota raise` | Opens Apple's request for a higher Private Cloud Compute limit, if Apple offers one. |
| `/agents` | Shows which AGENTS.md files are loaded. |
| `/reset` | Starts a new conversation. |
| `/quit` | Stops acme. You can also press Ctrl-D. |

Other commands:

```sh
acme tools            # list the tools
acme personas         # list the personas
acme models           # list the models and their quota
acme models --json    # the same, as JSON
acme doctor           # check the setup
acme --help           # all options
```

## Models and quota

acme can use two models:

| Name | Model | Context | Quota |
| --- | --- | --- | --- |
| `on-device` | Apple's system model. It runs on your Mac. | about 4,000 to 8,000 tokens | No quota. |
| `pcc` | Private Cloud Compute. It runs on Apple servers. | about 32,000 tokens | Apple sets a quota. |

Select the model with `--model` (or `-m`):

```sh
acme -m on-device     # default
acme -m pcc
acme -m auto          # use pcc while quota remains, then on-device
```

acme shows the quota in these places:

- `acme models` and `acme doctor` show each model, its context size, and its
  quota status: `below limit`, `approaching the limit`, or `limit reached`.
  When Apple gives a reset time, acme shows it in UTC.
- In a chat, `/quota` shows the same data and the token use of the
  conversation.
- After each answer, acme shows a warning when the quota is close to the
  limit or at the limit.
- In ACP, acme sends a `usage_update` after each turn. `_meta.acme.quota` has
  the quota status. The model selector also shows the quota of each model.

With `auto`, acme changes to the on-device model when Private Cloud Compute
stops for quota reasons. The change starts a new conversation.

### Context window

The on-device model has a small context window: 4,096 or 8,192 tokens,
depending on the Mac and the macOS version. acme sizes everything from the
window the model reports, at 2.5 bytes per token:

- AGENTS.md gets 10% of the window.
- One tool result gets at most 15% of the window.
- The instructions, the tool schemas, and all tool results of a conversation
  together get at most 60% of the window. The rest is room for your prompts
  and the answers. When this share is used up, tools tell the model to answer
  with what it has.
- When the model makes the same tool call twice and gets the same result,
  it gets a short note instead of the same text again.

There is no limit on the number of tool calls. Long chats can still fill the
window, because earlier prompts and answers stay in it. When that happens,
acme starts a new conversation and tells you.

To test how acme behaves on a smaller window than your Mac has, set
`ACME_CONTEXT_TOKENS` (for example `ACME_CONTEXT_TOKENS=4096`).

### Private Cloud Compute needs an entitlement

Apple allows Private Cloud Compute requests only from programs that have the
`com.apple.developer.private-cloud-compute` entitlement. The entitlement needs
a provisioning profile from your Apple Developer account. A plain `cargo
build` does not have it.

Without the entitlement:

- `acme models` still shows availability and quota.
- A request to `pcc` fails with a clear message.
- With `auto`, acme changes to the on-device model and continues.

To use Private Cloud Compute, sign `acme` with a profile that includes the
entitlement.

## Built-in tools

The built-in tools are in four groups. Each group can be turned off.

| Group | Tools | What they do |
| --- | --- | --- |
| `agents_md` | `load_agents_md` | Loads AGENTS.md instructions. Also adds them to the system prompt. |
| `files` | `read_file`, `list_dir`, `search_files`, `write_file`, `edit_file` | Read, find, and change files. |
| `shell` | `run_command` | Runs a command with `/bin/sh`. Stops after 120 seconds. |
| `subagents` | `delegate` | Gives a task to a helper with a different persona. |

Turn off groups, single tools, or MCP:

```sh
acme --disable shell
acme --disable subagents,agents_md
acme --disable write_file
acme --disable mcp              # no external MCP servers
acme --disable github.create_issue
```

Each tool description uses part of the small context. Turn off tools that you
do not need. The model then works better.

There is no limit on the number of tools or tool calls in a session.

## Permissions

The policy gives minimal protection. It is not a sandbox. Use it to keep
control during a demo.

| Mode | Behavior |
| --- | --- |
| `bypass` | Runs all tools. Does not ask. |
| `trusted` (default) | Allows file access and commands in trusted folders. Asks for the rest. |
| `allowlist` | Allows commands only when every program in the command is on the allow list. Asks for the rest. |
| `ask` | Asks before every command, every file change, and every MCP tool call. |

Rules:

1. The deny list always wins. It also applies in `bypass` mode.
2. The project folder (the nearest folder with `.git`) and the current folder
   are trusted.
3. acme reads every program in a command, also after `&&`, `;`, `|`, and after
   wrappers such as `sudo`, `env`, `xargs`, and `timeout`. There is no limit on
   the number of programs in a command.
4. acme does not allow commands with `$(...)`, backticks, `<(...)`, unclosed
   quotes, or a single word longer than 4 KiB automatically. It always asks
   for them (except in `bypass`).
5. acme resolves symbolic links before it checks a path.
6. When nobody can answer (no terminal, or `acme mcp`), "ask" means "no".

Examples:

```sh
acme --permission allowlist --allow git --allow 'cargo*'
acme --deny rm --deny curl
acme --trust ~/notes
acme --permission ask
```

When acme asks, you can answer `y` (yes), `a` (always for this session), or
`n` (no).

## AGENTS.md

acme reads `AGENTS.md` files and adds them to the system prompt. It reads them
in this order:

1. `~/.config/acme/AGENTS.md`
2. `AGENTS.md` in each folder from the project root to the current folder.

Deeper files are more specific. When the text is too long for the budget,
acme keeps the deeper files. acme removes `<!-- comments -->`.

The budget has no fixed maximum. By default it is 10% of the model's context
window (see "Context window" below): about 1 KB on a model with 4,096 tokens,
2 KB with 8,192 tokens, and 8 KB on Private Cloud Compute. Set any size with
`agentsMd.budget` in the config file.

Turn it off with `--disable agents_md`.

## Personas and subagents

A persona is a set of instructions and a list of tools. acme has these
personas:

| Persona | Purpose | Tools |
| --- | --- | --- |
| `default` | General coding help. | All |
| `reviewer` | Strict code review. | Read only |
| `explainer` | Explains code in simple words. | Read only |
| `planner` | Writes short, numbered plans. | None |
| `tester` | Finds edge cases. | Read, run commands |
| `skeptic` | Questions claims. | Read only |

Use a persona for the main agent:

```sh
acme --persona reviewer -p "Review src/lib.rs"
```

The main agent can also give a task to a subagent with the `delegate` tool.
For example: "Ask the reviewer to check main.rs". A subagent has its own
conversation. A subagent cannot start other subagents. Its tool calls use the
same permission policy.

Add your own persona as a Markdown file in `~/.config/acme/personas/` or in
`.acme/personas/` in the project:

```markdown
---
name: pirate
description: Answers like a pirate.
tools: read_file, list_dir
---
You are a pirate. Keep answers short.
```

`tools` is optional. Leave it out to allow all tools. Use `none` for no tools.

## MCP

### Add tools from MCP servers

acme can start MCP servers (stdio) and give their tools to the model. The
model sees each tool as `SERVER_TOOL`.

```sh
acme --mcp 'fs=npx -y @modelcontextprotocol/server-filesystem .'
```

Or put them in the config file (see below). By default, acme asks before each
MCP tool call. To allow tools without a question, use `--allow SERVER.TOOL` or
`--allow 'SERVER.*'`.

### Serve the built-in tools

`acme mcp` serves the built-in tools over MCP on stdin and stdout. Other
agents can use them:

```json
{
  "mcpServers": {
    "acme": { "command": "acme", "args": ["mcp", "--disable", "subagents"] }
  }
}
```

There is no person to ask in this mode. Thus "ask" means "no". Use
`--permission bypass` when the other agent asks for permission itself.

## ACP (editors)

`acme acp` runs acme as an ACP agent on stdin and stdout. For example, in Zed,
add this to `settings.json`:

```json
{
  "agent_servers": {
    "acme": { "command": "/Users/you/.cargo/bin/acme", "args": ["acp"] }
  }
}
```

acme supports:

- `initialize`, `session/new`, `session/prompt`, `session/cancel`,
  `session/close`.
- Streamed text and tool calls with status updates.
- `session/request_permission`, with "allow once", "always allow", and
  "reject".
- MCP servers (stdio) from `session/new`.
- Session config options: permission mode, model, and persona
  (`session/set_config_option`). Permission modes are also session modes
  (`session/set_mode`).
- `usage_update` after each turn, with quota data in `_meta.acme`.
- Live `notice` updates, when the client supports them. Other clients get the
  same information as agent text.
- Slash commands: `/persona`, `/model`, `/quota`, `/tools`.

`scripts/acp_smoke.py` drives `acme acp` like an editor. Use it as an example.

## Configuration file

Global: `~/.config/acme/config.json` (or `$XDG_CONFIG_HOME/acme/config.json`).

```json
{
  "permission": "allowlist",
  "model": "auto",
  "trusted": ["~/Projects"],
  "allow": ["git", "ls", "cargo*", "fs.*"],
  "deny": ["rm", "sudo"],
  "disable": ["subagents"],
  "persona": "default",
  "agentsMd": { "budget": 6000 },
  "mcpServers": {
    "fs": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."], "env": {} }
  }
}
```

Project: `.acme/config.json` in the project root. A project config can only
make acme stricter. It can add `deny` and `disable` entries, select a
stricter permission mode, select the on-device model, and lower the AGENTS.md
budget. acme ignores `trusted`, `allow`, `mcpServers`, a looser permission
mode, and a change to `pcc` or `auto` in a project config, and tells you so.
Thus a cloned repository cannot give itself more access, start programs, or
send your data off the Mac.

Command line options override the config files. Use `--no-config` to ignore
the files.

## Design

### The core: no `std`, no allocation, no `unsafe`

`crates/acme-core` has every decision: JSON, JSON-RPC, MCP, ACP, the
permission policy, the shell command reader, paths, AGENTS.md, personas,
config, models, quota, and dates.

- It is `#![no_std]` and does not use the `alloc` crate. It never allocates.
- It is `#![forbid(unsafe_code)]`. Clippy denies `unwrap`, `expect`, `panic`,
  and indexing that can panic.
- Input is borrowed. The JSON reader checks the input once, then reads values
  in place as byte ranges. It has no size limit.
- Output goes to a `Sink`. The program gives a growable string, so output has
  no size limit. Tests and proofs give fixed buffers.
- Lists of any length (programs in a command, flags, AGENTS.md files, tools)
  are streamed through iterators and callbacks, not stored.
- Numbers stay as text. Integers are parsed by hand. The core does not parse
  floating-point numbers.

The fixed limits are few. Each one is an explicit error, never silent
truncation:

| Limit | Value | What happens |
| --- | --- | --- |
| JSON nesting | 64 levels | The message is rejected. |
| Path length | 4 KiB (macOS allows 1 KiB) | The path is never trusted. |
| One word in a shell command | 4 KiB | The command is "complex", so acme asks. |

### The program: allocation only at the input edge

`crates/acme` does the I/O: terminal, files, processes, the MCP and ACP
transports, and the bridge to Swift. It reads each input (a line, a file, a
model reply) into one owned buffer, then calls the core with borrowed views.

All `unsafe` code is in `crates/acme/src/fm.rs`. Each `unsafe` block has a
`SAFETY` comment.

### The Swift bridge

`crates/acme/swift/AcmeBridge.swift` calls Foundation Models and exposes a C
API. It builds in Swift 6 language mode with complete concurrency checking.

- Nothing that is not `Sendable` crosses into a task. Rust contexts and
  tokens cross the boundary as `UInt64` values. Rust owns what they refer to.
- Swift calls Rust through C functions that Rust exports
  (`crates/acme/swift/AcmeRust/AcmeRust.h`), not through function pointers.
- Shared state uses `OSAllocatedUnfairLock`. There is no `@unchecked
  Sendable` and no `nonisolated(unsafe)`.
- Swift never blocks. Results go back through callbacks; Rust waits with its
  own `Mutex` and `Condvar`.
- Tool calls run on Rust threads. Swift waits for each one with a
  continuation, and Rust completes it exactly once, also if the tool panics.
- Foundation is used only where the Foundation Models API forces it: quota
  reset times are `Date` values, read once as epoch seconds. Tool schemas are
  built node by node from Rust, without `JSONSerialization`.

## Safety and verification

`scripts/check.sh` runs the checks. Run one step or all steps:

```sh
scripts/check.sh                 # all steps except live
scripts/check.sh kani            # one step
ACME_LIVE=1 scripts/check.sh test asan tsan live   # also call the real model
```

| Step | What it checks |
| --- | --- |
| `fmt`, `clippy` | Format and lints (warnings are errors). |
| `test` | Unit tests. With `ACME_LIVE=1`, also the tests that call the real model. |
| `nostd` | Builds acme-core for `aarch64-unknown-none`. That target has no `std` and no allocator, so the build fails if the core uses either. |
| `miri` | Runs the tests of both crates in Miri. |
| `asan`, `tsan`, `rtsan` | Runs the tests under AddressSanitizer, ThreadSanitizer, and RealtimeSanitizer. With `ACME_LIVE=1`, the tests also call the real model through the Swift bridge. |
| `msan`, `lsan`, `cfi` | MemorySanitizer, LeakSanitizer, and CFI for acme-core. They run on Linux only; on macOS the step prints why it is skipped. They have not been run yet. |
| `kani` | Proves properties of acme-core with the Kani model checker. Uses Kani's `-Z function-contracts` and `-Z stubbing`: some steps are proven on their own (with a contract) and then used in larger proofs. |
| `fuzz` | Runs each `cargo fuzz` target (16 targets) for `FUZZ_SECONDS`. |
| `live` | Tests with the real model, and the ACP smoke test. |

> **Status:** all 82 Kani harnesses pass. A full run takes several hours,
> because some proofs are split into many harnesses (see below).

The Kani proofs show, for example:

- The deny list always wins, in every mode.
- Outside `bypass`, a write outside trusted folders is never allowed
  automatically.
- A project config never makes the permission mode looser.
- Only the two exact "allow" answers approve a permission request.
- `pick` never selects a model that is unavailable or out of quota.
- The JSON reader and the shell reader do not panic on small inputs.
- Paths after normalization are absolute and have no `.` or `..`.
- The AGENTS.md text never exceeds its budget.
- Tool results never push the context past its share of the window.
- Integer output converts back exactly, for every `i64`.
- A JSON-RPC response carries the request id's text exactly as given.
- Dates convert back exactly for any day within about ±1 million years (the date steps are proven one by one
  with contracts, then the round trip is proven from those contracts).

The fuzz targets check the same properties on larger inputs. They also
compare new code with the earlier code where it was rewritten: `path_equiv`
(paths), `shell_equiv` (the shell reader, now one state machine over bytes),
and `json_equiv` (the JSON reader, now one loop with no recursion; it must
give the same error kinds and positions). `rpc_int_id` writes a response
for any `i64` id and reads the id back. The unit tests do the same for
AGENTS.md merging.

### What the checks do not cover

- Kani proofs use small, bounded inputs. Fuzzing covers larger inputs.
- Some proofs are split into several harnesses that together cover every
  input: paths (all 121 paths of up to 4 bytes over `/`, `.`, `a`, in 22
  parts), integer output (by number of digits, 19 parts), and the JSON-RPC
  id (by id length, 20 parts). Each part finishes in minutes; one harness
  for all inputs did not finish.
- That a reader finds an integer id in a JSON-RPC response is checked by
  the `rpc_int_id` fuzz target, not by Kani. Kani does not finish when it
  parses a long message with unknown bytes. Kani does prove the two other
  steps: the response holds the id text exactly, and that text reads back
  as the same number.
- Miri cannot run Swift code or start processes. These four tests are
  skipped in Miri:
  - `exec::tests::commands` (starts `/bin/sh`)
  - `fm::tests::live_tool_call`, `live_models_report`, `live_pcc` (call the
    real model through Swift)

  In acme-core, three tests that loop over many values are skipped in Miri
  because they are too slow there: `sink::tests::integers_match_std` and
  `json::tests::parse_i64_matches_std` (200,000 values each; Kani proves
  the integer round trip), and `time::tests::every_day_of_an_era` (146,097
  days; Kani proves that case).

  They all run in the normal tests and under the sanitizers. Miri does run the
  Rust side of the bridge callbacks (`respond_callbacks_round_trip`,
  `text_wait_round_trip`), with a second thread in place of Swift. Miri
  prints an "integer-to-pointer cast" warning there; it is expected, because
  contexts cross the bridge as integers made with `expose_provenance`.
- The completion of a tool call (`acme_tool_complete`) is Swift code, so only
  the sanitizers and the live tests check that path.
- macOS has no MemorySanitizer or LeakSanitizer. Rust's CFI needs
  linker-plugin LTO, and Apple's `ld` and `ld64.lld` do not accept the
  `-plugin-opt` flags that rustc passes. These three run only on Linux, for
  acme-core (`scripts/check.sh msan lsan cfi`). They have not been run yet.

## Why acme does not use the official Rust SDKs

The official ACP SDK (`agent-client-protocol`) and MCP SDK (`rmcp`) need
`std`, an allocator, and the tokio runtime. The core of acme has none of
these, and Kani and Miri work best on small, synchronous code. Thus acme has
its own small implementation of the parts it uses: JSON-RPC over stdio, MCP
tools (`initialize`, `tools/list`, `tools/call`, `ping`), and the ACP agent
methods in the list above.

## Project layout

```
crates/acme-core/            no_std, allocation-free core (logic, Kani proofs, unit tests)
crates/acme/                 the program (I/O)
  src/fm.rs                  Rust side of the Swift bridge (all unsafe code)
  swift/AcmeBridge.swift     Swift side of the bridge (Foundation Models)
  swift/AcmeRust/            C declarations of the callbacks Rust exports
fuzz/                        cargo fuzz targets
scripts/check.sh             all checks
scripts/acp_smoke.py         ACP test client
```

## Limits

- The on-device model is small. It sometimes does not call a tool, calls the
  wrong tool, or misses bugs.
- The context window is small. Tool results are cut to fit (see "Context
  window"). When a conversation is too long, acme starts a new one.
- Ctrl-C stops acme immediately. In ACP, `session/cancel` stops a turn.
- The permission policy is not a sandbox. Commands run as your user.

## License

MIT. See `LICENSE`.
