"use strict";

const http = require("node:http");
const crypto = require("node:crypto");

const LOOPBACK_HOST = "127.0.0.1";
const MAX_BODY_BYTES = 16 * 1024 * 1024;
const MAX_IMAGES_PER_MESSAGE = 8;
const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
const TOOL_MODE_AUTO = 1;
const TOOL_MODE_REQUIRED = 2;

function isLoopbackHost(host) {
  return host === LOOPBACK_HOST;
}

function isLoopbackHostAndPort(raw) {
  if (typeof raw !== "string") {
    return false;
  }
  const trimmed = raw.trim();
  if (trimmed.length === 0 || /\s/.test(trimmed)) {
    return false;
  }
  let host = trimmed;
  let portStr = null;
  if (trimmed.startsWith("[")) {
    const closeIdx = trimmed.indexOf("]");
    if (closeIdx < 0) {
      return false;
    }
    host = trimmed.slice(1, closeIdx);
    const rest = trimmed.slice(closeIdx + 1);
    if (rest.length > 0) {
      if (!rest.startsWith(":")) {
        return false;
      }
      portStr = rest.slice(1);
    }
  } else {
    const colonIdx = trimmed.lastIndexOf(":");
    if (colonIdx !== -1) {
      host = trimmed.slice(0, colonIdx);
      portStr = trimmed.slice(colonIdx + 1);
    }
  }
  if (portStr !== null) {
    if (!/^\d+$/.test(portStr)) {
      return false;
    }
    const port = Number(portStr);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      return false;
    }
  }
  const lower = host.toLowerCase();
  return lower === "127.0.0.1" || lower === "localhost" || lower === "::1";
}

function isOriginPermitted(rawOrigin) {
  if (rawOrigin === undefined) {
    return true;
  }
  if (typeof rawOrigin !== "string") {
    return false;
  }
  const trimmed = rawOrigin.trim();
  if (trimmed.length === 0) {
    return false;
  }
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return false;
  }
  return isLoopbackHostAndPort(parsed.host);
}

function isCrossSiteFetchHeader(fetchSite) {
  return typeof fetchSite === "string" && fetchSite.trim().toLowerCase() === "cross-site";
}

function safeJsonParse(raw) {
  return JSON.parse(raw, (key, value) => {
    if (key === "__proto__" || key === "constructor" || key === "prototype") {
      return undefined;
    }
    return value;
  });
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
    "X-Content-Type-Options": "nosniff",
    "Cache-Control": "no-store",
    ...extraHeaders,
  });
  res.end(body);
}

function sendError(res, status, message, type, extraHeaders) {
  sendJson(res, status, { error: { message, type } }, extraHeaders);
}

function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    const contentLength = Number(req.headers["content-length"]);
    if (Number.isFinite(contentLength) && contentLength > MAX_BODY_BYTES) {
      const err = new Error("Request body exceeds 16 MiB limit");
      err.statusCode = 413;
      err.errorType = "invalid_request_error";
      reject(err);
      return;
    }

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
        chunks.length = 0;
        req.resume();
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
        const parsed = safeJsonParse(raw);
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
      const parsed = safeJsonParse(rawArgs);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return parsed;
      }
    } catch {
      return {};
    }
  }
  return {};
}

function buildResponseFormatInstruction(responseFormat) {
  if (!responseFormat || typeof responseFormat !== "object") {
    return null;
  }
  if (responseFormat.type === "json_object") {
    return "Respond with a single valid JSON object only. Do not include markdown fences or surrounding prose.";
  }
  if (responseFormat.type === "json_schema") {
    const spec =
      responseFormat.json_schema && typeof responseFormat.json_schema === "object"
        ? responseFormat.json_schema
        : {};
    const name = typeof spec.name === "string" && spec.name.trim() ? spec.name.trim() : "response";
    const schema = spec.schema && typeof spec.schema === "object" ? spec.schema : {};
    return (
      `Respond with a single valid JSON object matching the schema "${name}" only. ` +
      `Do not include markdown fences or surrounding prose.\nSchema:\n${JSON.stringify(schema)}`
    );
  }
  return null;
}

function extractImageAttachments(content) {
  if (!Array.isArray(content)) {
    return [];
  }
  const images = [];
  const maxBase64Len = Math.ceil((MAX_IMAGE_BYTES * 4) / 3) + 4;
  for (const part of content) {
    if (images.length >= MAX_IMAGES_PER_MESSAGE) {
      break;
    }
    if (!part || part.type !== "image_url") {
      continue;
    }
    const rawUrl =
      typeof part.image_url === "string"
        ? part.image_url
        : part.image_url && typeof part.image_url.url === "string"
          ? part.image_url.url
          : null;
    if (!rawUrl || rawUrl.length > maxBase64Len + 64) {
      continue;
    }
    const match = /^data:(image\/(?:png|jpeg|jpg|webp|gif));base64,([A-Za-z0-9+/=_-]+)$/i.exec(
      rawUrl.trim()
    );
    if (!match || match[2].length > maxBase64Len) {
      continue;
    }
    let mime = match[1].toLowerCase();
    if (mime === "image/jpg") {
      mime = "image/jpeg";
    }
    const data = Buffer.from(match[2], "base64");
    if (data.length > MAX_IMAGE_BYTES) {
      continue;
    }
    images.push({ mime, data });
  }
  return images;
}

function convertMessages(messages, constructors, responseFormat) {
  const MessageCtor = constructors && constructors.LanguageModelChatMessage;
  const TextPartCtor = constructors && constructors.LanguageModelTextPart;
  const DataPartCtor = constructors && constructors.LanguageModelDataPart;
  const ToolCallPartCtor = constructors && constructors.LanguageModelToolCallPart;
  const ToolResultPartCtor = constructors && constructors.LanguageModelToolResultPart;
  const useVscodeCtors = Boolean(MessageCtor && MessageCtor.User && MessageCtor.Assistant);

  const formatInstruction = buildResponseFormatInstruction(responseFormat);
  const inputMessages = formatInstruction
    ? [{ role: "system", content: formatInstruction }, ...messages]
    : messages;

  return inputMessages.map((msg) => {
    const role = msg && typeof msg.role === "string" ? msg.role : "user";
    const text = extractTextContent(msg ? msg.content : "");
    const images = extractImageAttachments(msg ? msg.content : null);

    if (!useVscodeCtors) {
      const normalized = { role, content: text };
      if (images.length > 0) {
        normalized.images = images.map((img) => ({ mime: img.mime, bytes: img.data.length }));
      }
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
    if (images.length > 0 && DataPartCtor && typeof DataPartCtor.image === "function") {
      const parts = [];
      if (text.length > 0) {
        parts.push(TextPartCtor ? new TextPartCtor(text) : text);
      }
      for (const img of images) {
        parts.push(DataPartCtor.image(img.data, img.mime));
      }
      return MessageCtor.User(parts);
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

  if (
    typeof body.max_tokens === "number" &&
    Number.isFinite(body.max_tokens) &&
    body.max_tokens > 0
  ) {
    options.modelOptions = { max_tokens: Math.floor(body.max_tokens) };
  }

  return options;
}

async function estimateTokenCount(model, text, ctsToken) {
  if (typeof text !== "string" || text.length === 0) {
    return 0;
  }
  if (model && typeof model.countTokens === "function") {
    try {
      const counted = await model.countTokens(text, ctsToken);
      if (typeof counted === "number" && Number.isFinite(counted) && counted >= 0) {
        return Math.floor(counted);
      }
    } catch {
      // Fall back to deterministic char heuristic if countTokens rejects.
    }
  }
  return Math.ceil(text.length / 4);
}

function serializeMessagesForTokenCount(messages) {
  return messages
    .map((msg) => {
      const parts = [extractTextContent(msg ? msg.content : "")];
      if (msg && Array.isArray(msg.tool_calls)) {
        for (const tc of msg.tool_calls) {
          const fn = tc && tc.function ? tc.function : {};
          parts.push(`${fn.name || ""}:${typeof fn.arguments === "string" ? fn.arguments : JSON.stringify(fn.arguments || {})}`);
        }
      }
      return parts.filter(Boolean).join("\n");
    })
    .filter(Boolean)
    .join("\n");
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
  if (
    typeof requestedModel !== "string" ||
    requestedModel.length === 0 ||
    requestedModel === "default" ||
    requestedModel === "subrun-default"
  ) {
    return models.find((m) => m && m.id === "auto") || models[0];
  }
  const needle = requestedModel.toLowerCase();
  return (
    models.find((m) => m && m.id === requestedModel) ||
    models.find((m) => m && m.family === requestedModel) ||
    models.find((m) => m && m.name === requestedModel) ||
    models.find(
      (m) =>
        m &&
        ((typeof m.id === "string" && m.id.toLowerCase().startsWith(needle)) ||
          (typeof m.family === "string" && m.family.toLowerCase().startsWith(needle)))
    ) ||
    models.find((m) => m && m.id === "auto") ||
    models[0]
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
    try {
      if (!isLoopbackHostAndPort(req.headers.host)) {
        sendError(res, 403, "Non-loopback Host header rejected", "forbidden_error");
        return;
      }
      if (
        isCrossSiteFetchHeader(req.headers["sec-fetch-site"]) ||
        !isOriginPermitted(req.headers.origin)
      ) {
        sendError(res, 403, "Cross-site request rejected", "forbidden_error");
        return;
      }
      if (!verifyBearerToken(req.headers.authorization, token)) {
        sendError(res, 401, "Unauthorized", "authentication_error", {
          "WWW-Authenticate": "Bearer",
        });
        return;
      }

      let url;
      try {
        url = new URL(req.url || "/", `http://${LOOPBACK_HOST}`);
      } catch {
        sendError(res, 400, "Invalid request URL", "invalid_request_error");
        return;
      }

      const pathname = url.pathname;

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
          if (status === 413) {
            req.on("error", () => {});
            req.resume();
          }
          sendError(res, status, err.message, err.errorType || "invalid_request_error", headers);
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

        const messages = convertMessages(body.messages, constructors, body.response_format);
        const options = buildRequestOptions(body, constructors);
        const cts = createCancellationController(constructors);
        const promptText = [
          buildResponseFormatInstruction(body.response_format) || "",
          serializeMessagesForTokenCount(body.messages),
        ]
          .filter(Boolean)
          .join("\n");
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
              "X-Content-Type-Options": "nosniff",
              Connection: "keep-alive",
            });
            headersSent = true;
            let sentRole = false;
            let toolCallIndex = 0;
            const completionParts = [];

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
                completionParts.push(part.text);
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
                completionParts.push(`${part.name}:${part.argumentsJson}`);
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
              const promptTokens = await estimateTokenCount(model, promptText, cts.token);
              const completionTokens = await estimateTokenCount(
                model,
                completionParts.join(""),
                cts.token
              );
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
                usage: {
                  prompt_tokens: promptTokens,
                  completion_tokens: completionTokens,
                  total_tokens: promptTokens + completionTokens,
                },
              });
              res.write("data: [DONE]\n\n");
              res.end();
            }
          } else {
            const textParts = [];
            const toolCalls = [];
            const completionParts = [];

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
                completionParts.push(part.text);
              } else if (part.kind === "tool_call") {
                completionParts.push(`${part.name}:${part.argumentsJson}`);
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
            const promptTokens = await estimateTokenCount(model, promptText, cts.token);
            const completionTokens = await estimateTokenCount(
              model,
              completionParts.join(""),
              cts.token
            );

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
              usage: {
                prompt_tokens: promptTokens,
                completion_tokens: completionTokens,
                total_tokens: promptTokens + completionTokens,
              },
            });
          }
        } catch (err) {
          if (!headersSent && !res.writableEnded) {
            const errMsg = err && typeof err.message === "string" ? err.message : "";
            const errCode = err && typeof err.code === "string" ? err.code : "";
            const combined = `${errCode} ${errMsg}`.toLowerCase();
            if (
              combined.includes("429") ||
              combined.includes("rate limit") ||
              combined.includes("too many requests") ||
              combined.includes("quota")
            ) {
              sendError(res, 429, "Language model rate limit exceeded", "rate_limit_error");
            } else {
              sendError(res, 502, "Language model request failed", "upstream_error");
            }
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
    } catch {
      if (!res.headersSent && !res.writableEnded) {
        sendError(res, 500, "Internal bridge error", "server_error");
      } else if (!res.writableEnded) {
        res.end();
      }
    }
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
