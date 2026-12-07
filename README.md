<h1 align="center">io</h1>

<p align="center">
  <strong>AI coding agent for the terminal</strong><br>
  <em>Built in Rust — powered by 13 LLM providers</em>
</p>

<p align="center">
  <img src="assets/io.png" width="600" alt="io terminal agent" />
</p>

<p align="center">
  <code>io</code> is an AI coding assistant that runs directly in your terminal.
  It reads, writes, edits, and understands code — with support for <strong>13 LLM providers</strong>,
  interactive sessions, tool execution, and permission sandboxing.
</p>

---

## Features

- **Multi-provider** — 13 LLM providers supported (Anthropic, OpenAI, Gemini, Groq, DeepSeek, Mistral, Ollama, Azure, Bedrock, OpenRouter, xAI, OpenCode Go, OpenCode Zen)
- **22 built-in tools** — `read`, `write`, `edit`, `multi_edit`, `notebook_edit`, `apply_patch`, `bash`, `glob`, `grep`, `ast_search`, `ast_replace`, `lsp`, `git`, `test_runner`, `sql_query`, `screenshot`, `fetch`, `web_search`, `todo_write`, `exit_plan_mode`, `spawn_agent`, `remember` for full codebase interaction
- **Code intelligence** — `lsp` asks the project's language server (rust-analyzer, pyright, typescript-language-server, gopls, clangd, …) for definitions, references, hover types, outlines and diagnostics; `ast_search` / `ast_replace` find and rewrite code by syntax tree (`$X.unwrap()`), built in for 15 languages
- **Checking work** — `test_runner` runs cargo / go / pytest / npm-style tests and reports counts and each failure; `screenshot` renders a page in headless Chrome so the model can see UI changes; `git` and `sql_query` read history and SQLite databases without a shell
- **Task list** — the model plans multi-step work with `todo_write`; the checklist renders live in the scrollback
- **Plan mode** — Shift+Tab cycles *default → accept edits → plan*. Plan mode is read-only; the model researches, then proposes a plan with `exit_plan_mode` for you to approve
- **Safe editing** — files must be read before they are edited, and edits are refused if the file changed on disk since the read (by you, a formatter, another process)
- **Images & PDFs** — `read` shows images to vision models and extracts PDF text; attach images with `@shot.png`, drag-and-drop, or Ctrl+V from the clipboard
- **Web search** — `web_search` (DuckDuckGo out of the box; Brave or Tavily with an API key) with domain allow/block lists; `fetch` turns HTML into readable text and can answer a `prompt` about a page
- **Extended thinking** — `/think`, Alt+T or `[thinking]` config, plus `think` / `think hard` / `ultrathink` keywords, on Anthropic, Bedrock, Gemini and OpenAI reasoning models
- **MCP servers** — connect any Model Context Protocol server (stdio, streamable HTTP or SSE); its tools appear as `mcp__<server>__<tool>`. Claude-compatible `.mcp.json`, `io mcp add|list|get|remove`, `/mcp`
- **Hooks** — run your own shell commands around tool calls, prompts, turns, sessions, notifications and compaction; they can veto a call, ask for confirmation, or feed context back to the model
- **Rule-based permissions** — `allow` / `ask` / `deny` rules such as `Bash(npm run test:*)`, `Read(./.env)` and `WebFetch(domain:docs.rs)` in layered `settings.json` files (user, project, local, managed), plus `/permissions` and `--add-dir`
- **Memory** — `CLAUDE.md` / `AGENTS.md` at user, project, nested and local levels, `@import`s, `# note` quick-add, `/memory` and `/init`
- **OS sandbox** — optional bubblewrap (Linux) / Seatbelt (macOS) confinement for `bash`: read-only filesystem, hidden credentials, and no network or only the domains you list (`sandbox.allowedDomains`)
- **Safety rails** — a dry-run preview of what a bash command would delete or overwrite before you approve it, an audit log of every tool call (`/audit`), secret redaction in tool output, and per-directory permission profiles (`readOnly`, `noAccess`, `ask`, `allowEdits`)
- **Output styles & status line** — `/output-style` (concise, explanatory, learning, or your own) and a user-supplied status-line command
- **Headless mode** — `io -p "prompt"` with stdin piping, `--output-format text|json|stream-json`, `--max-turns`, `--allowedTools`, `--permission-mode`
- **Sessions** — `/resume`, `--resume <id>`, `/rename`, `/fork`, `/branches` (forks as a tree), `/export`, `/clear`, `/undo`; git helpers `/review`, `/commit`, `/pr` and `io --worktree`
- **Custom agents and commands** — a markdown file in `.io/agents/` defines an agent (full, or a sub-agent with a tool list); one in `.io/commands/` becomes a slash command with `$ARGUMENTS` / `$1`…`$9`
- **Parallel sub-agents** — `spawn_agent` runs up to four read-only sub-agents side by side
- **Agent memory** — the `remember` tool saves durable notes to `.io/MEMORY.md` (or `~/.io/MEMORY.md`), loaded into every later session
- **Smarter compaction** — `/compact N` keeps the last N turns as they are, and `/pin` keeps chosen turns word for word
- **Repo map** — an optional map of the symbols in each source file (`session.repo_map`, `/repomap`) so the model knows the codebase's shape from the first turn
- **Review changes** — `/changes` shows what the last turn (or N turns, or the whole session) changed, side by side or unified, and lets you revert single hunks; the model is told what you reverted
- **Search and timeline** — `/search` (and `io session search`) finds any prompt or reply across every session; `/timeline` lists this session turn by turn with tool calls, failures, edits and cost, and opens the transcript at a turn
- **Live meter** — tokens and cost of the running turn in the status row, updating while the model streams
- **Inline images** — images a tool returns (a `read` of a PNG, a `screenshot`) are drawn in the scrollback in kitty, Ghostty, iTerm2 and WezTerm
- **Model routing** — `[router]` sends sub-agents, compaction summaries and `fetch` page questions (or any agent role) to a cheaper or faster model, from any configured provider
- **CI watcher** — `/ci` (and automatically after `/pr`) watches the pull request's checks; when they fail, `/ci fix` hands the failing logs to the agent
- **Notifications** — a desktop notification (or a webhook) when a long turn finishes or a tool call needs approval while you are in another window
- **Prompt editing** — history (Up/Down, Ctrl+R), multi-line input, Vim mode, Ctrl+O transcript, Ctrl+B to background a command, messages queued while the model works
- **Cost tracking** — Built-in API cost calculation with `/cost` command for supported providers
- **Interactive & single-shot modes** — Full-screen REPL with splash screen, prompt bar, and scrollback
- **Color themes** — 12 built-in themes (dark/light) with live `/theme` switcher
- **Permission sandbox** — Allow/deny/prompt modes with granular bash command control and security-hardened command validation
- **Session persistence** — SQLite-backed conversation history, resume anytime
- **Smart rewind** — `/rewind` (or press Esc twice) restores files to an earlier point in the chat and truncates the session to match
- **Streaming responses** — Real-time token-by-token streaming with live indicator
- **Fast & lightweight** — Built in Rust, minimal dependencies, no Node.js or Python required
- **Provider switching** — Change providers on the fly with `/connect` and `/model`
- **Project-level config** — Per-project `.io/config.toml` initialization with `io init`
- **Interactive picker** — Arrow-key menus for agents, providers, models, and themes
- **Agent cycling** — Tab key at empty prompt to swap agents mid-session
- **@file mentions** — Type `@path/to/file` to inline file or directory contents
- **Project context** — Reads `AGENTS.md` / `CLAUDE.md` from the project root and injects them as context so agents understand your conventions automatically
- **Smart write permissions** — Most agents (build, debug, docs, refactor, …) auto-approve `write`/`edit` calls; plan, git, review, security, and test always prompt

## Quick Start

```bash
# Install
cargo install --path .

# Start interactive mode
io

# Or run a single command
io "explain this codebase"
```

On first run, `io` creates a default configuration at `~/.io/config.toml`.
Use `/connect` inside the REPL to set up your preferred LLM provider.

When a new `io` release adds config options, your existing config file is
auto-upgraded on load: missing keys are filled in from defaults, your values
are preserved, and OAuth tokens (`~/.io/oauth.toml`) and API keys
(`~/.io/keys.toml`) are never touched.

## Security

The permission sandbox system provides defense-in-depth protection against command injection and unauthorized execution:

**Permission Modes**:
- `allow` — Auto-approve all tool executions
- `agent` — Agent decides (default): read-only and caution-level commands run without asking; destructive and network commands still prompt. Sub-agent spawns are delegated to the agent (sub-agents inherit the same checker and fail closed). The user's `allowed_commands`/`denied_commands` always win.
- `prompt` — Ask user for approval for anything beyond read-only commands (strict)
- `deny` — Block all tool executions

```bash
# Switch modes
io config set permissions.default agent     # agent decides (default)
io config set permissions.default prompt    # strict: ask for anything non-read-only
io config set permissions.default allow     # fully autonomous
io config set permissions.default deny      # deny everything

# Allow/deny specific commands (coordinated with every mode, persisted in config)
io config set permissions.allowed_commands '["ls", "git", "cargo", "curl"]'
io config set permissions.denied_commands '["rm", "sudo"]'

# Opt into read-only network fetches in agent mode (curl to stdout, wget -O-,
# and the fetch tool). File-writing, upload, and custom-method network
# commands still prompt.
io config set permissions.allow_network_fetch true
```

**Security Features**:
- **Semantic command analyzer**: Classifies every bash command as `Safe`, `Caution`, or `Destructive` before execution — `ls`, `git status`, `cargo check` are auto-allowed; `rm -rf`, `dd`, `git reset --hard` always prompt
- **Granular bash approvals**: "Always" approvals are command-specific (approving `ls -la` won't approve `rm -rf`)
- **Command normalization**: Handles path obfuscation (`/bin/rm` → `rm`, `r\m` → `rm`)
- **Injection prevention**: Detects command substitution (`$(rm)`, `` `rm` ``), chaining (`;`, `&`, `|`), and subshells
- **Conservative denylist**: Any dangerous token denies the entire command
- **Strict allowlist**: Requires all pipeline heads to be explicitly allowed
- **Expansion guard**: Commands containing `$`, backtick, or `(` bypass auto-allow (static analysis can't classify them safely)
- **Privilege escalation gated**: `sudo`/`su`/`pkexec` always prompt unless explicitly allowlisted, and `sudo` is analyzed by the command it elevates — `sudo rm -rf /` is destructive, never hidden behind `sudo`

**Command Safety Classifications**:
| Level | Examples | Prompt mode | Agent mode |
|---|---|---|---|
| `Safe` | `ls`, `cat`, `grep`, `git status`, `cargo check`, `find` (no `-delete`) | Auto-allowed | Auto-allowed |
| `Caution` | `mv`, `git commit`, `rm file.txt`, `sed -i`, `chmod`, `mkdir` | Prompts | Auto-allowed (agent decides) |
| `Destructive` | `rm -rf`, `dd`, `git reset --hard`, `git push --force`, `mkfs.*` | Prompts | Prompts |
| Network | `curl`, `wget`, `ssh`, `scp` | Prompts | Prompts (unless allowlisted, or read-only fetch with `allow_network_fetch = true`) |
| Privilege | `sudo`, `su`, `pkexec` | Prompts | Prompts (unless allowlisted) |

**Ecosystem-agnostic build tool classification** — subcommands are classified consistently across all package managers:

| Subcommand | Ecosystems | Level |
|---|---|---|
| `test`, `build`, `check`, `lint`, `fmt`, `doc`, `bench`, `audit` | npm/yarn/pnpm/bun, cargo, go, pip, mvn/gradle, dotnet, … | `Safe` — auto-allowed |
| `list`, `show`, `freeze`, `outdated`, `tree`, `info` | pip, npm, cargo, go mod | `Safe` — auto-allowed |
| `install`, `add`, `update`, `upgrade`, `remove` | all | `Caution` — prompts |
| `publish`, `deploy`, `release` | npm, cargo, mvn | `Caution` — prompts |
| `run <script>` | npm/yarn/pnpm/bun | Safe or Caution based on script name |
| `go mod download/verify/graph/why` | go | `Safe` — read-only module ops |
| `go mod tidy/edit` | go | `Caution` — rewrites go.sum |

`make`/`cmake`/`ninja` targets are always `Caution` — Makefile rules are opaque to static analysis.

**Defended Attack Vectors**:
- Path obfuscation, command substitution, environment injection
- Command chaining with `;`, `&`, `|`, `&&`, `||`
- Subshells, brace groups, HEREDOC, process substitution

**Before you approve a command** — when `bash` asks, io first says what the command would touch, without running it:

```
    ⚠ deletes build/ (directory · 1,204 files · 38.2 MB)
    ⚠ overwrites out.txt (2.0 KB)
    ⚠ git reset --hard: discards changes to 2 files: src/a.rs, src/b.rs
  allow "bash" (rm -rf build && make > out.txt && git reset --hard)?
```

It covers `rm`/`rmdir`/`shred`/`truncate`, `mv`/`cp` that replace a file, `chmod`/`chown`, `sed -i`, `dd of=`, redirections that overwrite, `find -delete`, and git commands that throw work away (`reset --hard`, `clean -f`, `checkout -- …`, `restore`, `branch -D`, `stash drop/clear`, `push --force`, which it asks git about read-only). Globs are expanded like the shell would; commands with `$…` or backticks are reported as unknowable instead.

**Audit log** — every tool call, including denied and hook-blocked ones, is appended to `~/.io/audit.jsonl` (mode 0600, rotated at 20 MB): time, session, directory, tool, input, how it was decided (`allowed`, `approved`, `denied`, `blocked`), outcome, duration and the start of the output. `/audit` shows the last 200, `/audit 50` the last 50, `/audit bash` or `/audit denied` filters them.

**Secret redaction** — tool output is scanned for credentials before the model sees it, before it is saved to the session database and before it reaches the audit log: Anthropic/OpenAI/AWS/GitHub/GitLab/Slack/Google/Stripe/Hugging Face/npm keys, PEM private keys, JWTs, passwords in URLs, and `UPPER_CASE_SECRET=value` assignments. Each becomes `[REDACTED <kind>]` (an assignment keeps its name) and the model is told values were hidden. Files on disk are never changed; the model just can't quote a secret back, so it edits around it.

```toml
[security]
redact_secrets = true   # hide credentials in tool output
audit_log = true        # record every tool call in ~/.io/audit.jsonl
```

## Modes

### Interactive REPL

```bash
io
```

Launches an interactive session with a streaming agent loop. Commands:

| Command | Description |
|---|---|---|
| `/help` | Show available commands |
| `/new`, `/clear` | Start a new session |
| `/resume` | Go back to an earlier session (shows its last turns) |
| `/rename <name>` | Name this session |
| `/fork` | Branch this session into a copy and continue on it |
| `/branches` | This session's forks as a tree; pick one to switch to it |
| `/undo` | Undo the last turn: restore the files it changed and put its prompt back in the input box |
| `/export [file]` | Write this session to a Markdown file |
| `/agent` | Switch agent mode (build, plan, debug, refactor, and custom full agents) |
| `/connect` | Set up a provider interactively (with live model fetching) |
| `/login` | Sign in with OAuth (ChatGPT / Claude) |
| `/model` | Switch between configured providers |
| `/theme` | Switch UI color theme (12 themes) |
| `/cost` | Show API cost summary for the current session |
| `/compact [N]` | Summarize the conversation, keeping the last N turns (and pinned ones) as they are |
| `/pin [n]` | Pin turn n (default: the last) so `/compact` keeps it word for word; again to unpin |
| `/repomap` | Show the symbol map of the source files |
| `/status` | Version, model, mode, settings files, rules, memory files, MCP, sandbox |
| `/audit [N \| text]` | Recent tool calls from the audit log, with how each was decided |
| `/changes [all \| N]` | Review the file changes of the last turn (N turns, the whole session) and revert hunks |
| `/timeline` | This session turn by turn: tool calls, failures, edits, cost; Enter opens a turn |
| `/search <words>` | Search every session's prompts and replies; pick a match to open it |
| `/ci [PR \| stop \| status \| fix]` | Watch a pull request's CI checks; `/ci fix` has the agent fix the failures |
| `/context` | Where the context window is going (`/context refresh` re-fetches model limits) |
| `/todos` | The model's current task list |
| `/hooks` | Configured hooks |
| `/agents` | Built-in and custom agents and sub-agents |
| `/permissions [allow\|ask\|deny <rule> \| remove <rule>]` | Show or edit permission rules |
| `/add-dir <dir>` | Let file tools reach another directory this session |
| `/memory` | Open a memory file (`CLAUDE.md`…) in `$VISUAL` / `$EDITOR` |
| `/init` | Have the agent analyze the project and write a `CLAUDE.md` |
| `/output-style [name]` | Change how the agent talks |
| `/review [PR number\|branch]` | Review uncommitted changes, a PR or a branch |
| `/commit [note]`, `/pr [note]` | Commit in this repository's own style; open a pull request |
| `/doctor` | Check the installation and environment |
| `/vim` | Toggle Vim-style prompt editing |
| `/logout [provider]` | Sign out of an OAuth login |
| `/usage` | Same as `/cost` |
| `/terminal-setup` | Multi-line input and image paste setup |
| `/bug` | How to report a problem |
| `/mcp` (`/mcp reconnect`) | List MCP servers and their status; restart them |
| `/rewind` (or press Esc twice) | Restore files to an earlier point in the chat |
| `/plan` | Enter or leave plan mode |
| `/think [on\|off\|low\|medium\|high\|<tokens>]` | Toggle extended thinking, or set its token budget |
| `/exit`, `/quit`, `/q` | Exit the session |
| `!<cmd>` | Run a shell command directly |
| `/<custom>` | A command from `.io/commands/*.md` or `~/.io/commands/*.md` |

| Key | Action |
|---|---|
| Tab (empty prompt) | Cycle through the full agents |
| Shift+Tab | Cycle the working mode: default → accept edits → plan |
| Alt+T | Toggle extended thinking |
| Ctrl+V | Attach an image from the clipboard (needs `pngpaste`, `wl-paste` or `xclip`) |
| Esc Esc | Open `/rewind` |
| Up / Down | Browse earlier prompts |
| Ctrl+R | Search earlier prompts |
| Alt+Enter, Ctrl+J, `\` at end of line | New line (Shift+Enter too, in terminals with the kitty keyboard protocol) |
| Ctrl+O | Full transcript with tool calls (scrollable) |
| Ctrl+B | Move the running `bash` command to a background job |
| `# note` | Save a note to memory |

Anything typed while the model is working is queued and sent, in order, when
the turn finishes (Esc cancels the turn and drops the queue).

Type `@path/to/file` to expand file or directory contents inline; image files
(`@shot.png`, or `@"path with spaces.png"`) are attached to the message
instead. Dragging an image file into the terminal does the same.

**Working modes.** The mode shows in the status row. *Accept edits* approves
file changes (`write`, `edit`, `multi_edit`, `notebook_edit`) without asking —
the sensitive-path and project-root guards still apply. *Plan mode* is
read-only: file changes and anything but provably read-only shell commands are
refused, whatever `permissions.default` says. When the plan is ready the model
calls `exit_plan_mode` and you choose between *approve and accept edits*,
*approve and keep the edit prompts*, or *keep planning*.

**Extended thinking.** `/think` (or Alt+T, or `thinking.enabled = true`) makes
the model reason before answering, with a token budget (`/think 12000`,
`thinking.budget_tokens`). Independently, a keyword raises thinking for one
turn: `think` (4K tokens, only as an instruction such as "think about…"),
`think hard` / `megathink` (10K), `ultrathink` (32K). Turn the keywords off with
`thinking.keywords = false`. Anthropic and Bedrock use the `thinking` parameter,
Gemini 2.5+ `thinkingConfig`, and OpenAI o-series / GPT-5 `reasoning_effort`
(low / medium / high by budget); other providers ignore it. Reasoning is shown
as a dimmed `(thought)` block.

**Reviewing changes.** `/changes` lists every file the last turn changed through
the file tools (`/changes 3` for the last three turns, `/changes all` for the
session) and shows each file's hunks against how it was before — side by side in
terminals at least 140 columns wide, unified otherwise (`s` switches). `j`/`k`
move between hunks, `n`/`p` between files, Space toggles a hunk, `r`/`a` revert
or keep it, `R`/`A` the whole file, Enter applies and q/Esc leaves everything as
it is. Reverted hunks get their old text back; a new file with every hunk
reverted is deleted again. The next prompt tells the model which files you
reverted, so it re-reads them before editing. Like `/rewind`, it only sees
changes made with the file tools, not with `bash`.

**Timeline and search.** `/timeline` shows one row per turn — time, tool calls
(and how many failed), tokens and cost, the prompt. `t` unfolds each turn's tool
calls, `f` cycles the filter (all turns, turns with tool calls, with failures,
that edited files), Enter opens the transcript at that turn. `/search tokenizer
bug` searches the prompts and replies of every session (SQLite FTS5; every word
must appear, the last one may be a prefix); picking a match switches to that
session and opens the transcript at the turn. `io session search <words>` does
the same from the shell.

**Live meter.** While a turn runs, the status row shows its tokens and cost so
far — `↑12.3K ↓1.2K · $0.042` — counting each finished model call exactly and
estimating the response still streaming (marked `~`). The last turn's figures
stay until the next prompt.

**Inline images.** When a tool returns an image, kitty and Ghostty (kitty
graphics protocol, PNG) and iTerm2 and WezTerm (inline images, any format) draw
it in the scrollback, at most 60 columns wide; other terminals, and tmux or
screen, show `[image png 800×600]`. `IO_INLINE_IMAGES=0` turns this off,
`=kitty` or `=iterm` forces a protocol.

**CI watcher.** `/ci` finds the current branch's pull request (or the one you
name: `/ci 42`, a branch or a URL) with `gh pr view` and checks
`gh pr checks` every `poll_seconds` in the background while you keep working.
When every check has finished the prompt wakes up: on success it says so; on
failure it lists the failed checks, fetches their logs (`gh run view
--log-failed`, the part around the error, secrets redacted) and puts `/ci fix`
in the empty input box — Enter sends the agent a prompt with the logs, framed
as data, asking it to fix the failures locally (it won't commit or push unless
you ask). With `auto_fix` that prompt goes straight away. After a `/pr` turn
the watch starts on its own. `/ci status` and `/ci stop` do what they say; a
desktop notification follows `[notifications]`. Needs the GitHub CLI, signed in.

```toml
[ci]
watch_after_pr = true
auto_fix = false
poll_seconds = 30
timeout_minutes = 60
```

**Notifications.** A turn that takes at least `min_seconds` and ends while the
terminal is not focused (terminals report focus; one that doesn't counts as
unfocused), or a tool call waiting for approval while you are away, sends a
desktop notification — `osascript` on macOS, `notify-send` on Linux, otherwise
the terminal's own (OSC 9) and a bell — and, if set, POSTs
`{"event", "title", "message", "seconds", "cwd"}` to a webhook:

```toml
[notifications]
desktop = true
webhook = "https://ntfy.sh/my-io-topic"   # optional
min_seconds = 30
```

The TUI features a splash screen with centered logo and command reference,
a fixed prompt bar at the bottom showing agent/model/provider and context usage,
mouse scrollback through session history, and streaming tool call visualization
with syntax-colored diffs. The splash input box grows to fit longer prompts
(up to the terminal width) instead of truncating; only content that still
doesn't fit at that width falls back to `…` truncation. Thought blocks are
rendered in the active theme's accent and muted colors.

### Single-shot

```bash
io "summarize the changes in src/"
```

Runs one turn and prints the response, then exits.

### Headless

```bash
io -p "summarize the changes in src/"                  # prompt as an argument
git diff | io -p "review this diff"                    # piped input comes first
io -p "run the tests" --allowedTools "Bash(cargo test:*) Read" --max-turns 5
io -p "list the TODOs" --output-format json            # one JSON object with the result
io -p "fix the lint errors" --output-format stream-json # one JSON event per line
```

Nothing can answer a permission prompt in headless mode, so anything that would
ask is denied: pre-approve what the run needs with `--allowedTools`,
`settings.json` rules, or `--permission-mode acceptEdits|bypassPermissions`.
`json` output has `type`, `subtype` (`success`, `error_max_turns`,
`error_during_execution`), `is_error`, `result`, `session_id`, `num_tool_calls`,
`total_cost_usd` and `usage`; `stream-json` emits `system`/`init`, `text`,
`thinking`, `tool_use`, `tool_result`, `permission_denied`, `usage` events and a
final `result`. The exit code is 1 on error. With a prompt argument and a
silent open stdin (cron, CI) io stops waiting for piped input after 3 seconds.

### Flags

```bash
io --new                         # Start a fresh session (ignore history)
io --continue                    # Resume the last session
io --resume <id>                 # Resume a session by id or unique prefix
io --model anthropic             # Override the default provider
io --add-dir ../shared           # Let file tools reach another directory
io --permission-mode plan        # default | acceptEdits | plan | bypassPermissions
io --allowedTools "Bash(git log:*) Read"   # pre-approve rules
io --disallowedTools "Bash(rm:*)"          # refuse rules
io --append-system-prompt "Answer in French."
io --max-turns 10                # cap model calls per turn (default 20)
io --worktree [name]             # start in a new git worktree on its own branch
```

## Supported Providers

| Provider | Config key | Default Model |
|---|---|---|
| **Anthropic** | `anthropic` | `claude-sonnet-4-20250514` |
| **OpenAI** | `openai` | `gpt-4o` |
| **Google Gemini** | `gemini` | `gemini-2.5-pro` |
| **Groq** | `groq` | `llama-3.3-70b-versatile` |
| **Ollama** | `ollama` | `llama3.2` |
| **Azure OpenAI** | `azure` | `gpt-4o` |
| **AWS Bedrock** | `bedrock` | `anthropic.claude-3-5-sonnet-20241022-v2:0` |
| **Mistral AI** | `mistral` | `mistral-large-latest` |
| **DeepSeek** | `deepseek` | `deepseek-chat` |
| **OpenRouter** | `openrouter` | `anthropic/claude-sonnet-4` |
| **xAI (Grok)** | `xai` | `grok-3-beta` |
| **OpenCode Go** | `opencode_go` | `deepseek-v3` |
| **OpenCode Zen** | `opencode_zen` | `opencode/claude-sonnet-4` |

## Configuration

Configuration is stored in `~/.io/config.toml` (global) and optionally `.io/config.toml` (per-project).

```toml
[provider]
default = "anthropic"

[provider.anthropic]
model = "claude-sonnet-4-20250514"
base_url = "https://api.anthropic.com/v1"
api_key_env = "ANTHROPIC_API_KEY"

[session]
auto_compact = true
memory_enabled = true
max_turns = 100
repo_map = false        # send a map of the symbols in each source file (/repomap)

[permissions]
default = "agent"       # "allow" | "agent" | "prompt" | "deny"
allowed_commands = []
denied_commands = ["rm", "sudo"]

[thinking]
enabled = false         # reason before answering on every turn (/think, Alt+T)
budget_tokens = 8000    # token budget for that reasoning
keywords = true         # "think" / "think hard" / "ultrathink" raise it for one turn

[security]
redact_secrets = true   # hide credentials in tool output from the model and the logs
audit_log = true        # every tool call in ~/.io/audit.jsonl (/audit)

[notifications]
desktop = true          # notify when a long turn ends or a call needs approval while you're away
min_seconds = 30        # shorter turns never notify
# webhook = "https://…" # also POST a JSON description of the event

[ci]
watch_after_pr = true   # watch the pull request's checks after /pr
auto_fix = false        # send the fix prompt as soon as checks fail
poll_seconds = 30
timeout_minutes = 60

# [router] — see "Model routing" below.

# Hooks and MCP servers are described in their own sections below.

# Optional: theme = "ocean"  (default, ocean, rose, forest, sunset, mono, breeze, ink, dawn, sand, mint, dusk)
```

### Web search backend

`web_search` needs no setup (it uses DuckDuckGo's keyless HTML endpoint, which
may rate-limit). For a dependable backend export `BRAVE_API_KEY` (Brave Search)
or `TAVILY_API_KEY` (Tavily); `IO_SEARCH_BACKEND=duckduckgo|brave|tavily`
forces one. Like `fetch`, it prompts unless `permissions.allow_network_fetch`
is on in agent mode.

### Hooks

Hooks are shell commands that run (with `sh -c`, in the project root) at points
in the agent's life. They are read from the **global** `~/.io/config.toml` only —
a cloned repo can never plant a command that runs on your machine.

```toml
[[hooks.pre_tool_use]]
matcher = "bash|mcp__github__*"   # tool names joined by "|", `*` globs; omit = all tools
command = "./scripts/guard.sh"    # exit 2 blocks the call; stderr is shown to the model
timeout_ms = 10000                # optional, default 30000

[[hooks.post_tool_use]]
matcher = "write|edit"
command = "cargo fmt"             # stdout is appended to the tool result

[[hooks.user_prompt_submit]]
command = "git status --short"    # stdout becomes extra context; exit 2 rejects the prompt

[[hooks.stop]]                    # after a turn completes
command = "notify-send 'io finished'"

[[hooks.session_start]]           # once per session; stdout becomes context for the first prompt
command = "git log --oneline -5"

[[hooks.session_end]]             # /new, exit, or the end of a single-shot run
command = "./scripts/cleanup.sh"

[[hooks.notification]]            # fire-and-forget: io is waiting for a permission answer
command = "notify-send 'io needs you'"

[[hooks.pre_compact]]             # before /compact or auto-compact; exit 2 cancels,
command = "echo 'Keep the list of failing tests'"   # stdout guides the summary
```

Each hook receives a JSON description of the event on stdin (plus `IO_HOOK_EVENT`
and `IO_TOOL_NAME` in the environment). Exit `0` is success, exit `2` blocks, and
any other failure (crash, timeout) is logged and ignored, so a broken guard fails
open. A hook may instead print JSON on stdout:

| Field | Effect |
|---|---|
| `"decision": "block"` (or `"deny"`) + `"reason"` | Block, as with exit 2 |
| `"decision": "ask"` | Force a permission prompt even if the call would auto-run |
| `"decision": "allow"` | No effect — a hook can never grant permission the sandbox withholds |
| `"additionalContext"` | Extra text for the model |
| `"continue": false` + `"stopReason"` | Stop the turn |

`pre_tool_use` runs before the permission check and can only restrict. Sub-agents
inherit the parent's tool hooks, so delegating can't sidestep a guard.

### MCP servers

[Model Context Protocol](https://modelcontextprotocol.io) servers add tools from
outside io. Servers are configured in the Claude-compatible `mcpServers` format:

```json
{
  "mcpServers": {
    "github": { "type": "http", "url": "https://api.example.com/mcp",
                "headers": { "Authorization": "Bearer ${GITHUB_TOKEN}" } },
    "files":  { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
                "env": { "LOG": "${LOG_LEVEL:-info}" } }
  }
}
```

- **User scope** — `~/.io/mcp.json`; **project scope** — `.mcp.json` in the project root.
- `type` is `stdio`, `http` or `sse` (inferred from `command` / `url`). `${VAR}` and `${VAR:-default}` are expanded in commands, args, env, URLs and headers.
- **Project servers need approval.** `.mcp.json` is untrusted input that can name any command, so io asks once per server at startup (approve and remember / skip / never). Changing a server's definition asks again. Non-interactive runs skip unapproved servers.

```bash
io mcp add files npx -y @modelcontextprotocol/server-filesystem .   # stdio (options go before the name)
io mcp add -t http --scope project -H "Authorization: Bearer ${TOKEN}" api https://x.dev/mcp
io mcp add -e API_KEY=abc server ./server-binary
io mcp list      # connects and shows status / tool counts
io mcp get files # configuration, secrets masked
io mcp remove files
```

Tools are named `mcp__<server>__<tool>`. They prompt by default; control them with
`permissions.allowed_commands` / `denied_commands` — `mcp__github` or `mcp__github__*` covers a whole
server, `mcp__github__search_issues` one tool, and deny wins. In plan mode only
tools their server marks `readOnlyHint` run. Hooks see MCP calls like any other
tool. Timeouts: `IO_MCP_STARTUP_TIMEOUT_MS` (20 s) and `IO_MCP_TOOL_TIMEOUT_MS`
(60 s). `/mcp` lists servers; `/mcp reconnect` restarts them.

### settings.json and permission rules

Permission rules, the default working mode, output style, status line and the
bash sandbox live in `settings.json` files, merged lowest to highest precedence:

| Scope | File |
|---|---|
| user | `~/.io/settings.json` |
| project (shared) | `.io/settings.json` |
| local (personal) | `.io/settings.local.json` — add it to `.gitignore` |
| managed | `$IO_MANAGED_SETTINGS`, else `/etc/io/managed-settings.json` (`/Library/Application Support/io/managed-settings.json` on macOS) |

```json
{
  "permissions": {
    "allow": ["Bash(npm run test:*)", "Bash(git status)", "Edit(src/**)", "WebFetch(domain:docs.rs)"],
    "ask":   ["Bash(git push:*)"],
    "deny":  ["Read(./.env)", "Read(**/*.pem)", "Bash(rm:*)", "mcp__github__delete_repo"],
    "additionalDirectories": ["../shared"],
    "defaultMode": "acceptEdits",
    "directories": { "vendor": "readOnly", "secrets": "noAccess", "migrations": "ask" }
  },
  "outputStyle": "concise",
  "editorMode": "vim",
  "statusLine": { "type": "command", "command": "~/.io/statusline.sh" },
  "sandbox": { "enabled": true, "writablePaths": ["~/.cargo"],
               "allowedDomains": ["crates.io", "static.crates.io", "github.com"] }
}
```

- **Rules** are `Tool` or `Tool(specifier)`. `Bash(prefix:*)` matches a command and its arguments at a word boundary, `Bash(exact command)` matches exactly, `*` is a wildcard. `Read(...)` covers `read`/`glob`/`grep` and `Edit(...)` (alias `Write`) covers `write`/`edit`/`multi_edit`/`notebook_edit`; paths are `./rel` or `/rel` (project root), `~/…`, `//absolute`, or a bare pattern like `*.env` that matches at any depth. `WebFetch(domain:x.com)` covers the domain and its subdomains. MCP tools: `mcp__server`, `mcp__server__*`, or an exact name.
- **Precedence is deny > ask > allow**, in every permission mode — `permissions.default = "allow"` still honours deny and ask rules. A deny or ask rule fires if it matches *any* part of a compound command (`a && b`, pipes, `$(…)`, backticks, env-prefixed or `/bin/`-qualified forms); an allow rule must cover *every* part and never applies to a command with expansions or redirections. Allow rules never lift plan mode, the sensitive-path or project-root guards, or `denied_commands`.
- **The shared project file is untrusted** (a cloned repository can ship one), so it may only *restrict*: `deny`/`ask` rules, an output style and `sandbox.enabled: true`. `allow` rules, `additionalDirectories`, `defaultMode`, `statusLine` and the rest of `sandbox` come from the user, local and managed files only. The managed file can also set `"allowManagedPermissionRulesOnly": true` to make its rules the only ones in force.
- **Directory profiles** (`permissions.directories`) are shorthand for path rules: `readOnly` = deny `Edit(dir)`, `noAccess` = deny `Read(dir)` and `Edit(dir)`, `ask` = ask `Edit(dir)`, `allowEdits` = allow `Edit(dir)`. Directories are relative to the project unless they start with `/` or `~/`, and a profile covers everything inside. The shared project file may set any profile except `allowEdits`. Profiles bind the file tools; `bash` isn't path-checked, so pair them with the OS sandbox to confine shell commands too.
- `/permissions allow|ask|deny <rule>` and `/permissions remove <rule>` edit `settings.local.json`; `--add-dir` and `/add-dir` add directories for one run.

### Memory

io starts each conversation with your instructions: `~/.io/CLAUDE.md` (or
`AGENTS.md`), the project root's `AGENTS.md`, `CLAUDE.md` and `.io/CLAUDE.md`,
the same files in each directory down to where you started io, and
`CLAUDE.local.md` for personal notes (keep it out of version control). Files in
directories *below* the working directory are surfaced the first time the model
reads or edits a file there. A line like `@docs/style.md` imports another file
(five levels deep; code blocks and cycles are skipped); imports are confined —
project files can only import from the project, user files from your home
directory, and key/token/env files never. `# always run clippy` saves a note
(you pick which file), `/memory` opens one in your editor and `/init` has the
agent write a `CLAUDE.md` for the project.

The model keeps its own notes with the `remember` tool: a short fact (a build
quirk, a convention, a preference you stated) goes to `.io/MEMORY.md` (project,
`io init` adds it to `.gitignore`) or `~/.io/MEMORY.md` (`scope: user`), and is
loaded with the other memory files from then on. Each note is one bullet of at
most 500 characters; duplicates are skipped. Saving a note asks for permission
like an edit does, and plan mode refuses it.

### Custom agents

Each markdown file in `.io/agents/` (the project's) or `~/.io/agents/` (yours)
is an agent; its file name (`[a-z0-9_-]`) is the id and its body the system
prompt. Optional front matter:

```markdown
---
name: Reviewer
description: Reviews diffs for bugs
tools: read, glob, grep        # omit or `all` for a full agent
model: claude-haiku-4-5        # runs on this model (on the session's provider)
auto_allow_writes: true        # honoured in ~/.io/agents only
---
You review code for correctness …
```

An agent with every tool is a *full* agent: Tab and `/agent` switch to it. One
with a tool list is a *sub-agent* the model can delegate to with `spawn_agent`.
A project agent replaces a user agent with the same id; neither can replace a
built-in. Files are re-read before every prompt. A sub-agent's `model:` is
always a model of the session's provider, so an agent file from a repository
can't send your code to a different provider; `[router.agents]` in your own
config can (see Model routing).

`spawn_agent` also takes `tasks` — up to four `{agent_id, task}` pairs that run
at the same time. Only sub-agents that can't change anything (no `write`,
`edit`, `multi_edit`, `notebook_edit` or `bash`) may run in parallel; the
results come back together, and one failing doesn't sink the others.

### Custom slash commands

Each markdown file in `.io/commands/` or `~/.io/commands/` is a slash command
named after the file (`review-pr.md` → `/review-pr`; letters, digits, `-`, `_`
and `:`). Its body is the prompt sent to the model:

```markdown
---
description: Review a pull request
argument-hint: <number>
---
Review pull request #$1. Focus on $ARGUMENTS …
```

`$ARGUMENTS` is everything after the command and `$1`…`$9` its words; without
either, the arguments are appended. `@file` mentions in the body are expanded.
Commands show in the `/` popup and `/help`; a project command replaces a user
one, and built-in names can't be taken.

### Compaction, pins and the repo map

`/compact` summarizes the conversation into a summary the model sees in place
of the turns (a second compaction folds in the first summary). `/compact 3`
keeps the last three turns as they are, and `/pin` (the last turn) or `/pin 4`
marks turns that are never summarized; `/pin` again unpins. Auto-compaction at
80% of the context window keeps pinned turns too.

With `session.repo_map = true` (or the `/config` toggle) the model also gets a
map of the repository: each source file with the functions, types and classes
it defines (Rust, Python, JavaScript/TypeScript, Go, Java/Kotlin/Scala, Ruby),
within about 8,000 characters, files with the most symbols first and tests and
vendored code last. `.gitignore` is honoured. `/repomap` shows it.

### Model routing

Jobs that don't need the main model can run on a cheaper or faster one. Each
entry is `provider/model`, a provider id (its configured model), or a bare
model name on the session's provider; keys come from the usual places.

```toml
[router]
sub_agents = "anthropic/claude-haiku-4-5"   # every spawn_agent sub-agent
compact = "claude-haiku-4-5"                # /compact and auto-compaction summaries
fetch = "groq/llama-3.3-70b-versatile"      # fetch answering a prompt about a page

[router.agents]
explore = "gemini/gemini-2.5-flash"         # one sub-agent
plan = "anthropic/claude-opus-4-1"          # a full agent (Tab, /agent)
```

A sub-agent uses `[router.agents]`, then its own file's `model:`, then
`sub_agents`, then the main model. A `[router.agents]` entry for a full agent
picks its model whenever you switch to it; `--model` still wins, while `/model`
changes the default for the other agents (and says so). A route that can't be built falls back to the main
model; `/status` lists every route and whether it works. Costs are counted at
each route's own prices.

### OS sandbox

With `"sandbox": {"enabled": true}` the `bash` tool (and sub-agents' bash) runs
under bubblewrap on Linux (`bwrap` must be installed) or Seatbelt on macOS: the
filesystem is read-only except the project, the temp directory and
`sandbox.writablePaths`; `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.io` and similar are
hidden; and there is no network unless `sandbox.network` is true. If the sandbox
is enabled but unavailable, bash refuses to run rather than running unconfined.
`io doctor` shows which.

`sandbox.allowedDomains` opens the network to just those domains (a domain
covers its subdomains; `*.example.com` means subdomains only), and takes
precedence over `sandbox.network`. Commands get `HTTP_PROXY`/`HTTPS_PROXY`
pointing at a small filtering proxy inside io, and the sandbox lets them reach
nothing else: on macOS the Seatbelt profile allows only the proxy's localhost
port; on Linux bubblewrap keeps the network namespace isolated and io starts a
bridge inside it to the proxy's Unix socket. HTTPS goes through `CONNECT`
tunnels, so certificates are checked end to end as usual. Clients that ignore
the proxy variables can't connect at all, and a host not on the list gets
`403 … is not in sandbox.allowedDomains`.

### Output styles and status line

`/output-style` switches between `default`, `concise`, `explanatory` and
`learning`, or your own: a markdown file in `~/.io/output-styles/` or
`.io/output-styles/` (optional `name:`/`description:` front matter, the body is
added to the system prompt). `statusLine` runs a command before each prompt with
a JSON description of the session on stdin (`model`, `mode`, `cwd`, `context`, …);
its first output line replaces the `agent · model · provider` part of the status
row (escape sequences are stripped; two-second timeout).

### API Keys

Keys are stored in `~/.io/keys.toml` (with `chmod 600` on Unix). You can also use environment variables:

```toml
# ~/.io/keys.toml
anthropic = "sk-ant-..."
openai = "sk-proj-..."
```

Or set `api_key_env` in `config.toml` to reference an environment variable.

### OAuth Login (subscription access)

OpenAI and Anthropic also support signing in with your ChatGPT or Claude
account instead of an API key. This uses the OAuth 2.0 authorization-code flow
with PKCE; tokens are stored in `~/.io/oauth.toml` (with `chmod 600` on Unix)
and refreshed automatically as they expire.

```bash
# Sign in with ChatGPT (opens a browser, waits for the callback)
io login openai

# Sign in with a Claude subscription (opens a browser, paste the code back)
io login anthropic
```

`io login` marks the provider as OAuth-authenticated and makes it active. You
can also pick this flow interactively with `io connect`, or toggle it manually:

```bash
io config set provider.openai.auth oauth      # use ChatGPT login
io config set provider.openai.auth api_key    # back to API key
```

### Commands

```bash
# View current config
io config show

# Modify config
io config set provider.default anthropic
io config set session.auto_compact true
io config set session.repo_map true
io config set permissions.default allow

# Initialize io in the current project
io init

# Health check (non-zero exit if something is broken), updates, completions
io doctor
io update [--install]
io completions bash|zsh|fish|powershell|elvish
io logout [openai|anthropic]

# Manage MCP servers
io mcp add <name> <command-or-url> …
io mcp list

# OAuth sign-in (ChatGPT / Claude subscription)
io login openai
io login anthropic
```

### Session Management

```bash
# List sessions
io session list

# Show session details
io session show <id>

# Name, export (Markdown), fork or delete one — <id> may be a unique prefix
io session rename <id> "refactor of the parser"
io session export <id> [file.md]
io session fork <id>
io session delete <id>

# Every session as a tree, forks under the session they came from
io session tree

# Full-text search over every session's prompts and replies
io session search tokenizer bug [--limit 20]
```

## Architecture

```
io/
├── io/                          # CLI frontend (binary crate)
│   ├── Cargo.toml
│   └── src/
│       ├── main.rs              # Entry point, CLI parsing, subcommand dispatch
│       ├── tui.rs               # REPL orchestration: agent construction, slash command dispatch
│       ├── input.rs             # Readline loops (REPL + splash), popup helpers, @file resolution
│       ├── stream.rs            # Streaming event processing: ThinkParser, blink_and_print
│       ├── status.rs            # Working mode + thinking state, status-row badge, /think
│       ├── clipboard.rs         # Clipboard image paste (Ctrl+V) and dropped image paths
│       ├── cost.rs              # /cost report
│       ├── config_cmd.rs        # `io config …` and `io init` handlers
│       ├── mcp_cmd.rs           # `io mcp …`, shared MCP manager, project-server trust prompt
│       ├── headless.rs          # `io -p`: one turn without the TUI, text/json/stream-json
│       ├── run_opts.rs          # Per-run flags (--allowedTools, --append-system-prompt, …)
│       ├── permissions.rs       # settings.json rules → PermissionChecker, /permissions, --add-dir
│       ├── memory_cmd.rs        # `# note` quick-add and /memory
│       ├── style_cmd.rs         # /output-style
│       ├── statusline.rs        # the user's status-line command
│       ├── session_cmd.rs       # /resume, /export, /branches + `session tree`, /undo, replay lines,
│       │                        #   /timeline rows, /search hits and picker
│       ├── notify.rs            # desktop / webhook notifications for long turns and approvals
│       ├── ci.rs                # /ci: watch a PR's checks with gh, failure logs, fix prompt
│       ├── info_cmd.rs          # /status /context /hooks /agents /todos /bug reports
│       ├── doctor.rs            # `io doctor` / /doctor checks
│       ├── git_prompts.rs       # /review /commit /pr prompts
│       ├── worktree.rs          # `io --worktree`
│       ├── update.rs            # `io update`
│       ├── history.rs           # prompt history (Up/Down, Ctrl+R)
│       ├── vim.rs               # Vim-style prompt editing
│       ├── agent.rs             # Agent switching (/agent command, custom agents included)
│       ├── connect.rs           # Interactive provider setup wizard (13 providers)
│       └── model.rs             # Provider switching (/model command)
│
├── io-tui/                      # Terminal UI components (library crate)
│   ├── Cargo.toml
│   └── src/
│       ├── lib.rs               # Re-exports; the slash command list (built-in + custom)
│       ├── render.rs            # Terminal rendering: markdown, diffs, splash, prompt bar, scrollback
│       ├── picker.rs            # Terminal interactive picker (arrow keys, viewport)
│       ├── readline.rs          # Custom readline with slash commands
│       ├── pager.rs             # Scrollable full-screen viewer (Ctrl+O transcript, opened at a turn)
│       ├── review.rs            # /changes hunk review screen (side by side or unified)
│       ├── timeline.rs          # /timeline: turns, tool calls, filters
│       ├── inline_image.rs      # kitty / iTerm2 inline images, header dimensions
│       └── theme.rs             # Interactive theme picker
│
├── io-runtime/                  # Core engine (library crate)
│   ├── Cargo.toml
│   ├── tests/
│   │   ├── agent_loop.rs        # integration tests against a scripted mock provider
│   │   ├── mcp.rs               # MCP integration tests against a Python mock server
│   │   ├── lsp.rs               # lsp tool tests against a Python mock language server
│   │   └── fixtures/            # mock_mcp_server.py, mock_lsp_server.py
│   └── src/
│       ├── lib.rs               # Crate root — re-exports public API + load_project_context()
│       ├── agent.rs             # Agent loop: LLM completion + tool execution (sync & streaming)
│       ├── compact.rs           # /compact + auto-compact summarization (pins, keep-recent)
│       ├── commands.rs          # Custom slash commands from .io/commands/*.md
│       ├── repomap.rs           # Repo map: symbols per source file, ranked, within a budget
│       ├── rewind.rs            # /rewind — restore files to an earlier point in the chat
│       ├── review.rs            # /changes: changed files from snapshots, hunks, partial revert
│       ├── router.rs            # [router]: models for sub-agents, compaction, fetch, agent roles
│       ├── hooks.rs             # Lifecycle hooks: shell commands around tool calls, prompts, sessions
│       ├── settings.rs          # Layered settings.json (user/project/local/managed)
│       ├── rules.rs             # allow/ask/deny rules: Bash(…), Read(…), Edit(…), WebFetch(domain:…)
│       ├── instructions.rs      # Memory files: CLAUDE.md/AGENTS.md discovery, @imports, nested loading
│       ├── os_sandbox.rs        # bubblewrap / Seatbelt wrapper for bash
│       ├── netproxy.rs          # domain-filtering proxy for sandbox.allowedDomains (+ Linux bridge)
│       ├── dry_run.rs           # what a bash command would delete/overwrite, shown before approval
│       ├── audit.rs             # ~/.io/audit.jsonl: every tool call and how it was decided
│       ├── redact.rs            # secret redaction in tool output
│       ├── output_style.rs      # Output styles (built-in and custom markdown)
│       ├── export.rs            # Session → Markdown
│       ├── mcp/                 # MCP client: config + trust, stdio/HTTP/SSE transports, tools
│       ├── config.rs            # Config/schema (TOML), KeyStore, provider config structs
│       ├── types.rs             # Core data types — Session, Turn, ToolCallRecord, TurnUsage
│       ├── memory.rs            # SQLite-backed session persistence (CRUD) + FTS5 search index
│       ├── sandbox.rs           # Permission checker (allow/deny/prompt modes) + working modes (plan/accept edits)
│       ├── thinking.rs          # Extended thinking: per-turn budget, keywords, /think parsing
│       ├── command_safety.rs    # Semantic command classifier (Safe/Caution/Destructive)
│       ├── pricing.rs           # Per-token cost calculation for supported providers
│       ├── tools/               # Built-in tools (each with unit tests)
│       │   ├── mod.rs           # Tool trait, ToolRegistry, default_registry()
│       │   ├── file_state.rs    # FileTracker: read-before-edit + external-change detection
│       │   ├── read.rs          # Read text (offset/limit), images, PDFs, notebooks
│       │   ├── write.rs         # Write/create files, returns unified diff
│       │   ├── edit.rs          # Replace text (first or all occurrences), returns unified diff
│       │   ├── multi_edit.rs    # Several edits to one file, all-or-nothing
│       │   ├── notebook.rs      # .ipynb rendering + notebook_edit (replace/insert/delete cells)
│       │   ├── bash.rs          # Execute shell commands with timeout & workdir
│       │   ├── glob.rs          # Find files by glob pattern (sorted by mtime)
│       │   ├── grep.rs          # Search file contents with regex
│       │   ├── fetch.rs         # HTTP(S) GET → readable text, optional extraction prompt
│       │   ├── html.rs          # HTML → text converter used by fetch and web_search
│       │   ├── web_search.rs    # Web search (DuckDuckGo / Brave / Tavily) with domain filters
│       │   ├── todo.rs          # todo_write — the model's task list
│       │   ├── plan.rs          # exit_plan_mode — present a plan for approval
│       │   ├── apply_patch.rs   # apply_patch — unified-diff hunks to one file, matched by content
│       │   ├── ast.rs           # ast_search / ast_replace — structural search and rewrite (ast-grep)
│       │   ├── lsp.rs           # lsp — language server client, shared server pool
│       │   ├── git.rs           # git — read-only history without a shell
│       │   ├── test_runner.rs   # test_runner — detect, run, and summarise the tests
│       │   ├── sql_query.rs     # sql_query — read-only SQLite queries
│       │   ├── screenshot.rs    # screenshot — headless Chrome capture shown to the model
│       │   ├── remember.rs      # remember — save a durable note to .io/MEMORY.md
│       │   └── spawn.rs         # spawn_agent — delegate to sub-agents (up to 4 in parallel)
│       │
│       └── provider/            # LLM provider implementations
│           ├── mod.rs           # ProviderKind enum, CompletionModel trait, create_provider()
│           ├── anthropic.rs     # Anthropic Claude
│           ├── openai.rs        # OpenAI + 8 compat providers via OpenAICompatProvider
│           ├── gemini.rs        # Google Gemini
│           ├── azure.rs         # Azure OpenAI
│           └── bedrock.rs       # AWS Bedrock
│
├── io-agents/                   # Built-in agent definitions (library crate)
│   └── src/
│       ├── agent_config.rs      # AgentConfig + ToolAccess + auto_allow_writes
│       ├── custom.rs            # Custom agents from .io/agents/*.md and ~/.io/agents/*.md
│       └── builtin/             # build, plan, debug, explore, review, test,
│                                #   security, docs, git, refactor, general
│
├── .github/
│   └── workflows/
│       └── ci.yml               # CI: fmt, clippy, build, test on push/PR
├── assets/
│   └── io.png                   # Logo
├── Cargo.toml                   # Workspace root (resolver = "3")
└── README.md
```

### How It Works

1. **Input** — User types a prompt (interactive or single-shot)
2. **Project context** — On startup, `load_project_context()` reads `AGENTS.md` / `CLAUDE.md` from the project root and passes the content to the agent; it is injected as a synthetic user/assistant message pair so the model always has project conventions in context
3. **Agent loop** — The agent iterates up to 20 turns: sends conversation history + system prompt + project context + tool specs to the LLM
4. **Tool execution** — If the LLM requests a tool call, the agent executes it via `ToolRegistry`, checks permissions via `PermissionChecker`, and feeds results back to the model
5. **Streaming** — In interactive mode, text deltas stream to the terminal as they arrive; tool starts and completions are rendered inline (with syntax-colored diffs for `write`/`edit`)
6. **Persistence** — Each turn (with tool call records and token usage) is saved to SQLite for session resumption

### Message Flow

```
User Input
    │
    ▼
Agent.run_turn() / run_turn_streaming()
    │
    ├── Build Messages (system prompt + history + new input)
    │
    ├── CompletionModel.complete() / complete_stream()
    │       │
    │       ├── Text blocks → stream to user / accumulate
    │       └── ToolUse blocks → execute tools
    │               │
    │               ├── PermissionChecker.check_tool()
    │               ├── ToolRegistry.get().execute()
    │               └── Feed ToolResult back to model
    │
    └── Save Turn to SQLite (SessionStore)
```

## Built-in Tools

| Tool | Description |
|---|---|
| **`read`** | Read a file with optional `offset` (line number) and `limit`. Images (PNG/JPEG/GIF/WebP) are shown to the model; PDFs return page-tagged text (`pages` picks a range); `.ipynb` notebooks return cell by cell with outputs |
| **`write`** | Write or create a file. Existing files must have been read first. Returns a unified diff |
| **`edit`** | Replace the first (or, with `replace_all`, every) occurrence of `old_string` with `new_string`. The file must have been read and unchanged since. Returns a unified diff |
| **`multi_edit`** | Apply several edits to one file in order, all-or-nothing, in one write |
| **`notebook_edit`** | Replace, insert or delete a Jupyter notebook cell by id or index |
| **`bash`** | Execute shell commands with configurable `timeout` (ms) and `workdir` |
| **`glob`** | Find files by glob pattern, sorted by modification time (newest first) |
| **`grep`** | Search file contents with regex, optional file type filtering via `include` glob |
| **`fetch`** | Fetch a URL via HTTP(S) GET. HTML becomes readable text; pass `prompt` to get just the answer to a question about the page. Truncated past 100 KB. Blocks localhost/private/link-local hosts |
| **`web_search`** | Search the web; `allowed_domains` / `blocked_domains` filter results |
| **`todo_write`** | Create and update the task list shown live in the TUI |
| **`exit_plan_mode`** | Present a plan for approval while plan mode is active |
| **`apply_patch`** | Apply unified-diff hunks to one file. Hunks are found by their content (line numbers may be off or missing); all apply or none do; `@@ -0,0 …` creates a file |
| **`ast_search`** | Structural search: a code pattern with metavariables (`$X`, `$$$ARGS`) matched against the syntax tree of a file or directory |
| **`ast_replace`** | Rewrite every match of a structural pattern in one file, reusing the metavariables (`$X.unwrap()` → `$X?`) |
| **`lsp`** | Ask the language server: `diagnostics`, `definition`, `type_definition`, `implementation`, `references`, `hover`, `symbols`, `workspace_symbols` |
| **`git`** | Read-only git without a shell: `status`, `diff`, `log`, `show`, `blame`, `branches` |
| **`test_runner`** | Run the project's tests (detected runner, optional `filter`) and get pass/fail counts plus each failure's output |
| **`sql_query`** | Read-only SQL against a local SQLite file; no query = the schema |
| **`screenshot`** | Render a URL, `localhost:PORT` or HTML file in headless Chrome/Chromium and show the model the picture |
| **`spawn_agent`** | Delegate a scoped task to a restricted sub-agent, or (`tasks`) up to four read-only ones in parallel |
| **`remember`** | Save a short durable note to `.io/MEMORY.md` (or `~/.io/MEMORY.md`), loaded in later sessions |

MCP servers contribute further tools named `mcp__<server>__<tool>`.

### Code tools in detail

- **`lsp`** starts the language server for the file's language on first use and keeps it running for the session (one per project and command, shared by sub-agents): `rust-analyzer`; `pyright-langserver`, `basedpyright-langserver`, `pylsp` or `jedi-language-server`; `typescript-language-server`; `gopls`; `clangd`; `ruby-lsp` or `solargraph` — whichever is installed. `IO_LSP_RUST`, `IO_LSP_PYTHON`, `IO_LSP_TYPESCRIPT`, `IO_LSP_GO`, `IO_LSP_C`, `IO_LSP_RUBY` name another command; `IO_LSP_TIMEOUT_MS` (default 30 s) bounds each query. Positions are a 1-based `line` plus the `symbol` text on it. While the server indexes, empty answers are retried; diagnostics are returned once they settle. Servers may build the project to analyse it (as `cargo check` does), so `lsp` is treated like a read-only build command: it runs without asking, also in plan mode.
- **`ast_search` / `ast_replace`** use ast-grep's tree-sitter grammars for bash, C, C++, CSS, Go, HTML, Java, JavaScript, JSON, Kotlin, Python, Ruby, Rust, TSX/TypeScript and YAML. `$X` matches one node, `$$$ARGS` any number; comments and strings never match code. Search walks a directory (gitignore honoured); a rewrite is one file at a time.
- **`apply_patch`** and **`ast_replace`** are file edits like `edit`: the file must have been read first, `/rewind` and `/undo` restore it, accept-edits mode approves them, plan mode refuses them.
- **`test_runner`** detects the runner (`Cargo.toml` → `cargo test`, `go.mod` → `go test ./...`, `package.json` with a `test` script → npm, pnpm, yarn or bun by lockfile, pytest markers → pytest from `.venv` or PATH). The command is built from a template with the `filter` quoted, and permissions treat it exactly as that `bash` command: Bash rules, `denied_commands`, plan mode and the OS sandbox all apply, and "Always" approves that command. Timeout 10 minutes by default (`timeout`, up to 30).
- **`git`** runs `git` with an argument list (no shell), refuses revisions or paths that look like options, and turns off external diff, textconv and fsmonitor, so it can only read. **`sql_query`** opens the database read-only, refuses statements SQLite doesn't report as read-only, `ATTACH` and a second statement, and stops after 10 s. Both are confined to the project and covered by `Read(...)` rules.
- **`screenshot`** finds Chrome, Chromium, Edge or Brave (`IO_CHROME` overrides) and uses a throwaway profile. It may load localhost (that's the point), so it follows the network rules: it prompts unless `permissions.allow_network_fetch` is on in agent mode.

All tools implement the `Tool` trait with a JSON input schema exposed to the LLM, allowing autonomous discovery and use of parameters.

## Development

```bash
# Build
cargo build

# Run in development
cargo run -- "your prompt"
cargo run --

# Run tests (696 unit tests + 83 integration tests; the MCP and LSP tests need `python3`)
cargo test

# Add a new provider
# 1. Add a config struct in io-runtime/src/config.rs
# 2. Create a provider module in io-runtime/src/provider/
# 3. Add it to ProviderKind enum and create_provider() in provider/mod.rs
# 4. Add it to PROVIDERS array and match block in connect.rs
```

### Adding a New Tool

1. Create `io-runtime/src/tools/<name>.rs` implementing the `Tool` trait
2. Add it to `tool_by_name()` and `BUILTIN_TOOLS` in `tools/mod.rs`
3. The LLM will discover it automatically via tool specs

## License

MIT
