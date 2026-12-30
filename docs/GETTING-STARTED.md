# Getting started with subrun

This tutorial walks you from a fresh machine to your first working AI API call routed through a local subscription, plus a live look at the local Control Plane dashboard.

By the end of these steps, you will have a compiled `subrun` binary, a verified proxy call through your own subscription CLI, and a running local dashboard.

## What you need before you start

1. A macOS or Linux machine with Rust installed (`cargo --version` succeeds). If you do not have Rust, install it from `https://rustup.rs`.
2. At least one supported local AI subscription CLI installed and signed in on your host machine:
   - `claude` (Claude Code CLI)
   - `copilot` (GitHub Copilot CLI with ACP support)
   - `agy` (Antigravity CLI)
   - `codex-acp` (Codex ACP CLI)
   - `gemini` (Google Gemini CLI)
   - Or VS Code 1.95.0 or newer with the extension in [`extensions/subrun-lm-bridge`](../extensions/subrun-lm-bridge/README.md)

Verify that at least one CLI works on its own before you wrap it with `subrun`. For example, run:

```bash
claude --version
```

You should see a version string printed to your terminal.

## Step 1: Build and install subrun

Clone the repository and build a release binary:

```bash
git clone https://github.com/josh-quinn/subrun.git
cd subrun
cargo build --release
```

Install the binary onto your `PATH` so you can run `subrun` from any directory:

```bash
cargo install --path .
subrun --version
```

You should see `subrun 1.0.0` (or the current tagged version).

## Step 2: Run your first API-key tool through subrun

Most AI tools expect an environment variable such as `OPENAI_API_KEY` or `ANTHROPIC_API_KEY` and send HTTP requests to `api.openai.com` or `api.anthropic.com`.

Run the built-in test script inside `subrun exec`. Replace `claude` with any backend you signed into earlier (`copilot`, `agy`, `codex-acp`, `gemini`, or `vscode-lm`):

```bash
subrun exec --backend claude -- python3 fixtures/hostile_openai.py --stream
```

What happens when you run this command:

1. `subrun` starts a temporary local proxy and generates an in-memory certificate authority (CA) for this command only.
2. `subrun` launches `python3 fixtures/hostile_openai.py --stream` with a dummy key (`sk-subrun-local`) instead of any real credential.
3. The script sends an OpenAI API request. `subrun` intercepts it, translates it for `claude`, streams the answer back, and deletes the temporary proxy files when the script exits.

You should see streamed text output from your backend and exit status `0`.

## Step 3: Start a persistent proxy with the Control Plane UI

When you want several terminal sessions, an editor, or a container to share one proxy, run `subrun serve` with `--ui`:

```bash
subrun serve --backend claude --ui 127.0.0.1:8789
```

`subrun` prints the active addresses and a dashboard link to your terminal:

```text
subrun serve listening (backend=claude, tool_bridge=auto)
  HTTP facade : http://127.0.0.1:8787
  MITM proxy  : http://127.0.0.1:8788
  Control UI  : http://127.0.0.1:8789/#token=<64-hex-characters>
```

Open the printed `Control UI` URL in your browser. The `#token=...` fragment authenticates your browser session and clears itself from the address bar immediately.

You should see the **Live Traffic & Inspector** view with a green **live** SSE indicator at the bottom of the left sidebar.

## Step 4: Send a test request and inspect it live

Leave `subrun serve` running. Open a second terminal and send a standard OpenAI chat request using the dummy key:

```bash
export OPENAI_API_KEY="sk-subrun-local"
curl -sS http://127.0.0.1:8787/v1/chat/completions \
  -H "Authorization: Bearer ${OPENAI_API_KEY}" \
  -H "Content-Type: application/json" \
  -d '{
    "model": "gpt-4o",
    "messages": [{"role": "user", "content": "Reply with the word ok."}]
  }'
```

You should see a JSON completion response in the second terminal, and a new row appear immediately in the Control Plane **Request Stream**. Click the row to view its protocol, routing decision, latency, and token split in the **Request Inspector**. Raw prompts and API keys are never recorded.

Press `Ctrl-C` in the first terminal when you want to stop `subrun serve`.

## Step 5: Add a configuration file for pooling

When you have more than one subscription (for example `claude` and `copilot`), create `~/.config/subrun/config.json` from the example template:

```bash
mkdir -p ~/.config/subrun
cp config.example.json ~/.config/subrun/config.json
```

Edit `~/.config/subrun/config.json` so `pool` lists only the backends installed on your machine, then start `subrun serve` without `--backend`:

```bash
subrun serve --ui 127.0.0.1:8789
```

`subrun` reads `~/.config/subrun/config.json` automatically, routes traffic across your pool, and lets you pin, drain, ping, or edit configuration directly from the dashboard.

## Next steps

- Read [How subrun works](HOW-IT-WORKS.md) to understand the 5 interception tiers, tool calling, and credential isolation.
- Use the [Operator runbook](RUNBOOK.md) for Electron apps, Docker and Kali containers, hybrid local Ollama pre-routing, and Qubes VMs.
- Look up any flag, JSON key, or environment variable in the [Configuration reference](CONFIGURATION.md).
