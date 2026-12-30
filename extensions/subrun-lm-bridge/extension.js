"use strict";

const crypto = require("node:crypto");
const vscode = require("vscode");
const { createBridgeServer } = require("./server");

const TOKEN_SECRET_KEY = "subrunLmBridge.token";

let activeBridge = null;
let activeAddress = null;
let outputChannel = null;

function getOutputChannel() {
  if (!outputChannel) {
    outputChannel = vscode.window.createOutputChannel("Subrun LM Bridge");
  }
  return outputChannel;
}

async function resolveOrCreateToken(context) {
  const configured = vscode.workspace
    .getConfiguration("subrunLmBridge")
    .get("token", "");
  if (typeof configured === "string" && configured.trim().length > 0) {
    return configured.trim();
  }

  const stored = await context.secrets.get(TOKEN_SECRET_KEY);
  if (typeof stored === "string" && stored.trim().length > 0) {
    return stored.trim();
  }

  const generated = crypto.randomBytes(32).toString("hex");
  await context.secrets.store(TOKEN_SECRET_KEY, generated);
  return generated;
}

async function startBridge(context) {
  if (activeBridge) {
    const port = activeAddress ? activeAddress.port : "unknown";
    getOutputChannel().appendLine(`Bridge already running on 127.0.0.1:${port}`);
    return activeAddress;
  }

  const cfg = vscode.workspace.getConfiguration("subrunLmBridge");
  const host = cfg.get("host", "127.0.0.1");
  const port = cfg.get("port", 4000);
  const token = await resolveOrCreateToken(context);

  const bridge = createBridgeServer({
    host,
    port,
    token,
    lm: vscode.lm,
    constructors: {
      LanguageModelChatMessage: vscode.LanguageModelChatMessage,
      LanguageModelTextPart: vscode.LanguageModelTextPart,
      LanguageModelDataPart: vscode.LanguageModelDataPart,
      LanguageModelToolCallPart: vscode.LanguageModelToolCallPart,
      LanguageModelToolResultPart: vscode.LanguageModelToolResultPart,
      LanguageModelChatToolMode: vscode.LanguageModelChatToolMode,
      CancellationTokenSource: vscode.CancellationTokenSource,
    },
  });

  const addr = await bridge.start();
  activeBridge = bridge;
  activeAddress = addr;
  getOutputChannel().appendLine(`Listening on http://127.0.0.1:${addr.port} (bearer auth enabled)`);
  return addr;
}

async function stopBridge() {
  if (!activeBridge) {
    return;
  }
  const bridge = activeBridge;
  activeBridge = null;
  activeAddress = null;
  await bridge.stop();
  getOutputChannel().appendLine("Bridge stopped");
}

function activate(context) {
  context.subscriptions.push(
    vscode.commands.registerCommand("subrunLmBridge.start", async () => {
      try {
        const addr = await startBridge(context);
        vscode.window.showInformationMessage(
          `Subrun LM Bridge listening on http://127.0.0.1:${addr.port}`
        );
      } catch (err) {
        vscode.window.showErrorMessage(`Subrun LM Bridge failed to start: ${err.message}`);
      }
    }),
    vscode.commands.registerCommand("subrunLmBridge.stop", async () => {
      await stopBridge();
      vscode.window.showInformationMessage("Subrun LM Bridge stopped.");
    }),
    vscode.commands.registerCommand("subrunLmBridge.status", () => {
      if (activeBridge && activeAddress) {
        vscode.window.showInformationMessage(
          `Subrun LM Bridge running on http://127.0.0.1:${activeAddress.port} (bearer auth enabled)`
        );
      } else {
        vscode.window.showInformationMessage("Subrun LM Bridge is stopped.");
      }
    }),
    vscode.commands.registerCommand("subrunLmBridge.copyToken", async () => {
      const token = await resolveOrCreateToken(context);
      await vscode.env.clipboard.writeText(token);
      vscode.window.showInformationMessage("Subrun LM Bridge bearer token copied to clipboard.");
    })
  );

  const autoStart = vscode.workspace
    .getConfiguration("subrunLmBridge")
    .get("autoStart", false);
  if (autoStart) {
    startBridge(context).catch((err) => {
      getOutputChannel().appendLine(`Auto-start failed: ${err.message}`);
    });
  }
}

async function deactivate() {
  await stopBridge();
  if (outputChannel) {
    outputChannel.dispose();
    outputChannel = null;
  }
}

module.exports = {
  activate,
  deactivate,
  resolveOrCreateToken,
};
