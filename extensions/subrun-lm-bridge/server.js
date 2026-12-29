"use strict";

const http = require("node:http");
const crypto = require("node:crypto");

const LOOPBACK_HOST = "127.0.0.1";
const MAX_BODY_BYTES = 16 * 1024 * 1024;
const TOOL_MODE_AUTO = 1;
const TOOL_MODE_REQUIRED = 2;

function isLoopbackHost(host) {
  return host === LOOPBACK_HOST;
}

function verifyBearerToken(authHeader, expectedToken) {
  if (typeof expectedToken !== "string" || expectedToken.trim().length === 0) {
    return false;
  }
  if (typeof authHeader !== "string") {
    return false;
  }
  const match = /^Bearer (.+)$/i.exec(authHeader);
  if (!match) {
    return false;
  }
  const candidate = match[1];
  if (candidate.length === 0 || /\s/.test(candidate)) {
    return false;
  }
  const expectedDigest = crypto
    .createHash("sha256")
    .update(expectedToken, "utf8")
    .digest();
  const candidateDigest = crypto
    .createHash("sha256")
    .update(candidate, "utf8")
    .digest();
  return crypto.timingSafeEqual(expectedDigest, candidateDigest);
}

function sendJson(res, status, payload, extraHeaders) {
  const body = JSON.stringify(payload);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(body),
    ...extraHeaders,
  });
  res.end(body);
}

function sendError(res, status, message, type, extraHeaders) {
  sendJson(res, status, { error: { message, type } }, extraHeaders);
}

function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let total = 0;
    let settled = false;

    req.on("data", (chunk) => {
      if (settled) {
        return;
      }
      total += chunk.length;
      if (total > MAX_BODY_BYTES) {
        settled = true;
        const err = new Error("Request body exceeds 16 MiB limit");
        err.statusCode = 413;
        err.errorType = "invalid_request_error";
        reject(err);
        return;
      }
      chunks.push(chunk);
    });

    req.on("end", () => {
      if (settled) {
        return;
      }
      settled = true;
      const raw = Buffer.concat(chunks).toString("utf8");
      try {
        const parsed = JSON.parse(raw);
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
          const err = new Error("Request body must be a JSON object");
          err.statusCode = 400;
          err.errorType = "invalid_request_error";
          reject(err);
          return;
        }
        resolve(parsed);
      } catch {
        const err = new Error("Malformed JSON request body");
        err.statusCode = 400;
        err.errorType = "invalid_request_error";
        reject(err);
      }
    });

    req.on("error", () => {
      if (settled) {
        return;
      }
      settled = true;
      const err = new Error("Failed reading request body");
      err.statusCode = 400;
      err.errorType = "invalid_request_error";
      reject(err);
    });
  });
}

function extractTextContent(content) {
  if (typeof content === "string") {
    return content;
  }
  if (Array.isArray(content)) {
    return content
      .filter((part) => part && part.type === "text" && typeof part.text === "string")
      .map((part) => part.text)
      .join("\n");
  }
  return "";
}

function safeParseToolArguments(rawArgs) {
  if (rawArgs && typeof rawArgs === "object" && !Array.isArray(rawArgs)) {
    return rawArgs;
  }
  if (typeof rawArgs === "string" && rawArgs.trim().length > 0) {
    try {
      const parsed = JSON.parse(rawArgs);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return parsed;
      }
    } catch {
      return {};
    }
  }
  return {};
}

function convertMessages(messages, constructors) {
  const MessageCtor = constructors && constructors.LanguageModelChatMessage;
  const TextPartCtor = constructors && constructors.LanguageModelTextPart;
  const ToolCallPartCtor = constructors && constructors.LanguageModelToolCallPart;
  const ToolResultPartCtor = constructors && constructors.LanguageModelToolResultPart;
  const useVscodeCtors = Boolean(MessageCtor && MessageCtor.User && MessageCtor.Assistant);

  return messages.map((msg) => {
    const role = msg && typeof msg.role === "string" ? msg.role : "user";
    const text = extractTextContent(msg ? msg.content : "");

    if (!useVscodeCtors) {
      const normalized = { role, content: text };
      if (role === "assistant" && Array.isArray(msg.tool_calls)) {
        normalized.tool_calls = msg.tool_calls;
      }
      if (role === "tool" && typeof msg.tool_call_id === "string") {
        normalized.tool_call_id = msg.tool_call_id;
      }
      return normalized;
    }

    if (role === "system") {
      return MessageCtor.User(`[System instructions]\n${text}`);
    }
    if (role === "assistant") {
      const parts = [];
      if (text.length > 0) {
        parts.push(TextPartCtor ? new TextPartCtor(text) : text);
      }
      if (Array.isArray(msg.tool_calls) && ToolCallPartCtor) {
        for (const tc of msg.tool_calls) {
          const fn = tc && tc.function ? tc.function : {};
          const callId = tc && typeof tc.id === "string" ? tc.id : "";
          const name = typeof fn.name === "string" ? fn.name : "";
          const input = safeParseToolArguments(fn.arguments);
          parts.push(new ToolCallPartCtor(callId, name, input));
        }
      }
      return MessageCtor.Assistant(parts.length > 0 ? parts : "");
    }
    if (role === "tool") {
      const callId = typeof msg.tool_call_id === "string" ? msg.tool_call_id : "";
      if (ToolResultPartCtor) {
        const resultContent = TextPartCtor ? [new TextPartCtor(text)] : [text];
        return MessageCtor.User([new ToolResultPartCtor(callId, resultContent)]);
      }
      return MessageCtor.User(`[Tool result ${callId}]\n${text}`);
    }
    return MessageCtor.User(text);
  });
}

function buildRequestOptions(body, constructors) {
  const options = {};
  const toolModes = constructors && constructors.LanguageModelChatToolMode;
  const autoMode = toolModes && toolModes.Auto !== undefined ? toolModes.Auto : TOOL_MODE_AUTO;
  const requiredMode =
    toolModes && toolModes.Required !== undefined ? toolModes.Required : TOOL_MODE_REQUIRED;

  const rawTools = Array.isArray(body.tools) ? body.tools : [];
  let tools = rawTools
    .filter((t) => t && t.type === "function" && t.function && typeof t.function.name === "string")
    .map((t) => ({
      name: t.function.name,
      description:
        typeof t.function.description === "string" ? t.function.description : "",
      inputSchema:
        t.function.parameters && typeof t.function.parameters === "object"
          ? t.function.parameters
          : { type: "object" },
    }));

  const toolChoice = body.tool_choice;
  if (toolChoice === "none") {
    tools = [];
  } else if (toolChoice === "required") {
    if (tools.length > 0) {
      options.toolMode = requiredMode;
    }
  } else if (
    toolChoice &&
    typeof toolChoice === "object" &&
    toolChoice.type === "function" &&
    toolChoice.function &&
    typeof toolChoice.function.name === "string"
  ) {
    const targetName = toolChoice.function.name;
    tools = tools.filter((t) => t.name === targetName);
    if (tools.length > 0) {
      options.toolMode = requiredMode;
    }
  } else if (tools.length > 0) {
    options.toolMode = autoMode;
  }

  if (tools.length > 0) {
    options.tools = tools;
  }

  return options;
}

function createCancellationController(constructors) {
  if (constructors && typeof constructors.CancellationTokenSource === "function") {
    const cts = new constructors.CancellationTokenSource();
    return {
      token: cts.token,
      cancel: () => cts.cancel(),
      dispose: () => {
        if (typeof cts.dispose === "function") {
          cts.dispose();
        }
      },
    };
  }

  const listeners = new Set();
  const token = {
    isCancellationRequested: false,
    onCancellationRequested(listener) {
      if (token.isCancellationRequested) {
        listener();
        return { dispose() {} };
      }
      listeners.add(listener);
      return { dispose: () => listeners.delete(listener) };
    },
  };
  return {
    token,
    cancel() {
      if (token.isCancellationRequested) {
        return;
      }
      token.isCancellationRequested = true;
      for (const listener of listeners) {
        listener();
      }
      listeners.clear();
    },
    dispose() {
      listeners.clear();
    },
  };
}

function classifyStreamPart(part) {
  if (typeof part === "string") {
    return { kind: "text", text: part };
  }
  if (!part || typeof part !== "object") {
    return null;
  }
  if (typeof part.callId === "string" && typeof part.name === "string") {
    const argsJson =
      typeof part.input === "string"
        ? part.input
        : JSON.stringify(part.input !== undefined ? part.input : {});
    return {
      kind: "tool_call",
      id: part.callId,
      name: part.name,
      argumentsJson: argsJson,
    };
  }
  if (typeof part.value === "string") {
    return { kind: "text", text: part.value };
  }
  return null;
}

function selectModel(models, requestedModel) {
  if (!Array.isArray(models) || models.length === 0) {
    return null;
  }
  if (typeof requestedModel !== "string" || requestedModel.length === 0 || requestedModel === "default") {
    return models[0];
  }
  return (
    models.find((m) => m && m.id === requestedModel) ||
    models.find((m) => m && m.family === requestedModel) ||
    models.find((m) => m && m.name === requestedModel) ||
    null
  );
}

function writeSseChunk(res, payload) {
  res.write(`data: ${JSON.stringify(payload)}\n\n`);
}

function createBridgeServer(config = {}) {
  const host = config.host !== undefined ? config.host : LOOPBACK_HOST;
  const port = config.port !== undefined ? config.port : 4000;
  const token = config.token;
  const lm = config.lm;
  const constructors = config.constructors || {};

  if (!isLoopbackHost(host)) {
    throw new Error(`Refusing non-loopback host "${host}": bridge must bind strictly to 127.0.0.1`);
  }
  if (typeof token !== "string" || token.trim().length === 0) {
    throw new Error("Bridge bearer token must be a non-empty string");
  }
  if (!lm || typeof lm.selectChatModels !== "function") {
    throw new Error("Bridge requires an lm provider with selectChatModels()");
  }

  const server = http.createServer(async (req, res) => {
    let url;
    try {
      url = new URL(req.url || "/", `http://${LOOPBACK_HOST}`);
    } catch {
      sendError(res, 400, "Invalid request URL", "invalid_request_error");
      return;
    }

    const pathname = url.pathname;
    if (pathname.startsWith("/v1/")) {
      if (!verifyBearerToken(req.headers.authorization, token)) {
        sendError(res, 401, "Unauthorized", "authentication_error", {
          "WWW-Authenticate": "Bearer",
        });
        return;
      }
    }

    if (req.method === "GET" && pathname === "/v1/models") {
      try {
        const models = await lm.selectChatModels();
        const data = (Array.isArray(models) ? models : []).map((m) => {
          const entry = {
            id: m.id,
            object: "model",
            created: 0,
            owned_by: m.vendor || "vscode-lm",
          };
          if (typeof m.family === "string" && m.family.length > 0) {
            entry.family = m.family;
          }
          if (typeof m.name === "string" && m.name.length > 0) {
            entry.name = m.name;
          }
          return entry;
        });
        sendJson(res, 200, { object: "list", data });
      } catch {
        sendError(res, 502, "Failed to query language models", "upstream_error");
      }
      return;
    }

    if (req.method === "POST" && pathname === "/v1/chat/completions") {
      let body;
      try {
        body = await readJsonBody(req);
      } catch (err) {
        const status = err.statusCode || 400;
        const headers = status === 413 ? { Connection: "close" } : undefined;
        sendError(res, status, err.message, err.errorType || "invalid_request_error", headers);
        if (status === 413) {
          req.resume();
        }
        return;
      }

      if (!Array.isArray(body.messages)) {
        sendError(res, 400, "`messages` must be an array", "invalid_request_error");
        return;
      }

      let models;
      try {
        models = await lm.selectChatModels();
      } catch {
        sendError(res, 502, "Failed to query language models", "upstream_error");
        return;
      }

      const model = selectModel(models, body.model);
      if (!model) {
        sendError(res, 404, "No matching language model available", "model_not_found");
        return;
      }

      const messages = convertMessages(body.messages, constructors);
      const options = buildRequestOptions(body, constructors);
      const cts = createCancellationController(constructors);
      const onAborted = () => cts.cancel();
      const onClose = () => {
        if (!res.writableEnded) {
          cts.cancel();
        }
      };
      req.on("aborted", onAborted);
      res.on("close", onClose);

      const completionId = `chatcmpl-${crypto.randomUUID().replace(/-/g, "")}`;
      const created = Math.floor(Date.now() / 1000);
      const responseModel = model.id || body.model || "vscode-lm";
      const stream = Boolean(body.stream);
      let headersSent = false;

      try {
        const response = await model.sendRequest(messages, options, cts.token);
        if (cts.token.isCancellationRequested) {
          return;
        }

        if (stream) {
          res.writeHead(200, {
            "Content-Type": "text/event-stream; charset=utf-8",
            "Cache-Control": "no-cache",
            Connection: "keep-alive",
          });
          headersSent = true;
          let sentRole = false;
          let toolCallIndex = 0;

          for await (const rawPart of response.stream) {
            if (cts.token.isCancellationRequested || res.writableEnded) {
              break;
            }
            const part = classifyStreamPart(rawPart);
            if (!part) {
              continue;
            }
            if (part.kind === "text") {
              if (part.text.length === 0) {
                continue;
              }
              const delta = sentRole
                ? { content: part.text }
                : { role: "assistant", content: part.text };
              sentRole = true;
              writeSseChunk(res, {
                id: completionId,
                object: "chat.completion.chunk",
                created,
                model: responseModel,
                choices: [{ index: 0, delta, finish_reason: null }],
              });
            } else if (part.kind === "tool_call") {
              const delta = {
                ...(sentRole ? {} : { role: "assistant", content: null }),
                tool_calls: [
                  {
                    index: toolCallIndex,
                    id: part.id,
                    type: "function",
                    function: {
                      name: part.name,
                      arguments: part.argumentsJson,
                    },
                  },
                ],
              };
              sentRole = true;
              toolCallIndex += 1;
              writeSseChunk(res, {
                id: completionId,
                object: "chat.completion.chunk",
                created,
                model: responseModel,
                choices: [{ index: 0, delta, finish_reason: null }],
              });
            }
          }

          if (!cts.token.isCancellationRequested && !res.writableEnded) {
            writeSseChunk(res, {
              id: completionId,
              object: "chat.completion.chunk",
              created,
              model: responseModel,
              choices: [
                {
                  index: 0,
                  delta: {},
                  finish_reason: toolCallIndex > 0 ? "tool_calls" : "stop",
                },
              ],
            });
            res.write("data: [DONE]\n\n");
            res.end();
          }
        } else {
          const textParts = [];
          const toolCalls = [];

          for await (const rawPart of response.stream) {
            if (cts.token.isCancellationRequested) {
              break;
            }
            const part = classifyStreamPart(rawPart);
            if (!part) {
              continue;
            }
            if (part.kind === "text") {
              textParts.push(part.text);
            } else if (part.kind === "tool_call") {
              toolCalls.push({
                id: part.id,
                type: "function",
                function: {
                  name: part.name,
                  arguments: part.argumentsJson,
                },
              });
            }
          }

          if (cts.token.isCancellationRequested || res.writableEnded) {
            return;
          }

          const content = textParts.join("");
          const message = {
            role: "assistant",
            content: content.length > 0 ? content : toolCalls.length > 0 ? null : "",
          };
          if (toolCalls.length > 0) {
            message.tool_calls = toolCalls;
          }

          sendJson(res, 200, {
            id: completionId,
            object: "chat.completion",
            created,
            model: responseModel,
            choices: [
              {
                index: 0,
                message,
                finish_reason: toolCalls.length > 0 ? "tool_calls" : "stop",
              },
            ],
          });
        }
      } catch {
        if (!headersSent && !res.writableEnded) {
          sendError(res, 502, "Language model request failed", "upstream_error");
        } else if (!res.writableEnded) {
          res.end();
        }
      } finally {
        req.off("aborted", onAborted);
        res.off("close", onClose);
        cts.dispose();
      }
      return;
    }

    sendError(res, 404, "Not found", "invalid_request_error");
  });

  function start() {
    return new Promise((resolve, reject) => {
      const onError = (err) => {
        server.off("listening", onListening);
        reject(err);
      };
      const onListening = () => {
        server.off("error", onError);
        resolve(server.address());
      };
      server.once("error", onError);
      server.once("listening", onListening);
      server.listen(port, host);
    });
  }

  function stop() {
    return new Promise((resolve, reject) => {
      if (!server.listening) {
        resolve();
        return;
      }
      server.close((err) => (err ? reject(err) : resolve()));
    });
  }

  return { server, host, start, stop };
}

module.exports = {
  LOOPBACK_HOST,
  MAX_BODY_BYTES,
  isLoopbackHost,
  verifyBearerToken,
  createBridgeServer,
};
