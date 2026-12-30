import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const {
  MAX_BODY_BYTES,
  isLoopbackHost,
  verifyBearerToken,
  createBridgeServer,
} = require("../server.js");

const TEST_TOKEN = "secret-bridge-token-0123456789abcdef";

function createFakeLm({ models = [], onSendRequest } = {}) {
  let selectCalls = 0;
  let sendCalls = 0;
  return {
    get selectCalls() {
      return selectCalls;
    },
    get sendCalls() {
      return sendCalls;
    },
    async selectChatModels() {
      selectCalls += 1;
      return models.map((m) => ({
        ...m,
        async sendRequest(messages, options, token) {
          sendCalls += 1;
          if (!onSendRequest) {
            throw new Error("unexpected sendRequest");
          }
          return onSendRequest({ model: m, messages, options, token });
        },
      }));
    },
  };
}

async function withBridge(opts, fn) {
  const bridge = createBridgeServer({ host: "127.0.0.1", port: 0, token: TEST_TOKEN, ...opts });
  const addr = await bridge.start();
  const baseUrl = `http://127.0.0.1:${addr.port}`;
  try {
    await fn(baseUrl, addr);
  } finally {
    await bridge.stop();
  }
}

test("rejects non-loopback hosts and missing or blank bearer tokens synchronously", () => {
  const lm = createFakeLm();
  for (const host of ["0.0.0.0", "::", "localhost", "192.168.1.1", ""]) {
    assert.equal(isLoopbackHost(host), false);
    assert.throws(() => createBridgeServer({ host, port: 0, token: TEST_TOKEN, lm }));
  }
  assert.equal(isLoopbackHost("127.0.0.1"), true);

  for (const token of [undefined, null, "", "   "]) {
    assert.throws(() => createBridgeServer({ host: "127.0.0.1", port: 0, token, lm }));
  }

  assert.equal(verifyBearerToken(`Bearer ${TEST_TOKEN}`, TEST_TOKEN), true);
  assert.equal(verifyBearerToken(`bearer ${TEST_TOKEN}`, TEST_TOKEN), true);
  assert.equal(verifyBearerToken(`Basic ${TEST_TOKEN}`, TEST_TOKEN), false);
  assert.equal(verifyBearerToken("Bearer", TEST_TOKEN), false);
  assert.equal(verifyBearerToken("Bearer ", TEST_TOKEN), false);
  assert.equal(verifyBearerToken(`Bearer ${TEST_TOKEN} extra`, TEST_TOKEN), false);
  assert.equal(verifyBearerToken("Bearer wrong-token", TEST_TOKEN), false);
  assert.equal(verifyBearerToken(undefined, TEST_TOKEN), false);
});

test("enforces 401 bearer auth across /v1/* routes with zero model calls", async () => {
  const lm = createFakeLm({
    models: [{ id: "gpt-4o", vendor: "copilot", family: "gpt-4o", name: "GPT-4o" }],
  });

  await withBridge({ lm }, async (baseUrl) => {
    const badHeaders = [
      {},
      { Authorization: "Basic Zm9vOmJhcg==" },
      { Authorization: "Bearer" },
      { Authorization: "Bearer wrong-token" },
    ];

    for (const headers of badHeaders) {
      const r1 = await fetch(`${baseUrl}/v1/models`, { headers });
      assert.equal(r1.status, 401);
      const t1 = await r1.text();
      assert.equal(t1.includes(TEST_TOKEN), false);

      const r2 = await fetch(`${baseUrl}/v1/chat/completions`, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...headers },
        body: JSON.stringify({ model: "gpt-4o", messages: [{ role: "user", content: "hi" }] }),
      });
      assert.equal(r2.status, 401);
      const t2 = await r2.text();
      assert.equal(t2.includes(TEST_TOKEN), false);

      const r3 = await fetch(`${baseUrl}/v1/unknown`, { headers });
      assert.equal(r3.status, 401);
    }

    assert.equal(lm.selectCalls, 0);
    assert.equal(lm.sendCalls, 0);
  });
});

test("GET /v1/models returns OpenAI list backed by lm.selectChatModels()", async () => {
  const lm = createFakeLm({
    models: [
      { id: "copilot-gpt-4o", vendor: "copilot", family: "gpt-4o", name: "GPT-4o" },
      { id: "copilot-claude", vendor: "copilot", family: "claude-sonnet-4-5", name: "Claude" },
    ],
  });

  await withBridge({ lm }, async (baseUrl) => {
    const resp = await fetch(`${baseUrl}/v1/models`, {
      headers: { Authorization: `Bearer ${TEST_TOKEN}` },
    });
    assert.equal(resp.status, 200);
    const body = await resp.json();
    assert.equal(body.object, "list");
    assert.equal(body.data.length, 2);
    assert.equal(body.data[0].id, "copilot-gpt-4o");
    assert.equal(body.data[0].object, "model");
    assert.equal(body.data[0].owned_by, "copilot");
    assert.equal(body.data[1].id, "copilot-claude");
  });
});

test("POST /v1/chat/completions supports streaming SSE and JSON responses with tool_calls", async () => {
  let captured = null;
  const lm = createFakeLm({
    models: [{ id: "copilot-gpt-4o", vendor: "copilot", family: "gpt-4o", name: "GPT-4o" }],
    onSendRequest: ({ messages, options }) => {
      captured = { messages, options };
      return {
        stream: (async function* () {
          yield { value: "Checking " };
          yield { callId: "call_123", name: "get_weather", input: { city: "Dublin" } };
        })(),
      };
    },
  });

  const payload = {
    model: "gpt-4o",
    messages: [
      { role: "system", content: "Be concise." },
      { role: "user", content: "Weather in Dublin?" },
      {
        role: "assistant",
        content: null,
        tool_calls: [
          {
            id: "call_prev",
            type: "function",
            function: { name: "noop", arguments: '{"ok":true}' },
          },
        ],
      },
      { role: "tool", tool_call_id: "call_prev", content: "done" },
    ],
    tools: [
      {
        type: "function",
        function: {
          name: "get_weather",
          description: "Lookup weather",
          parameters: { type: "object", properties: { city: { type: "string" } } },
        },
      },
    ],
    tool_choice: "required",
  };

  await withBridge({ lm }, async (baseUrl) => {
    const sseResp = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ ...payload, stream: true }),
    });
    assert.equal(sseResp.status, 200);
    assert.ok(sseResp.headers.get("content-type").includes("text/event-stream"));
    const rawSse = await sseResp.text();
    const dataLines = rawSse
      .split("\n")
      .filter((line) => line.startsWith("data:"))
      .map((line) => line.slice(5).trim());
    assert.equal(dataLines.at(-1), "[DONE]");
    const chunks = dataLines.slice(0, -1).map((line) => JSON.parse(line));
    assert.equal(chunks[0].choices[0].delta.role, "assistant");
    assert.equal(chunks[0].choices[0].delta.content, "Checking ");
    assert.deepEqual(chunks[1].choices[0].delta.tool_calls[0], {
      index: 0,
      id: "call_123",
      type: "function",
      function: { name: "get_weather", arguments: '{"city":"Dublin"}' },
    });
    assert.equal(chunks.at(-1).choices[0].finish_reason, "tool_calls");

    assert.equal(captured.messages.length, 4);
    assert.equal(captured.messages[2].role, "assistant");
    assert.equal(captured.messages[3].tool_call_id, "call_prev");
    assert.equal(captured.options.tools.length, 1);
    assert.equal(captured.options.tools[0].name, "get_weather");
    assert.equal(captured.options.toolMode, 2);

    const jsonResp = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ ...payload, stream: false }),
    });
    assert.equal(jsonResp.status, 200);
    const jsonBody = await jsonResp.json();
    assert.equal(jsonBody.choices[0].message.role, "assistant");
    assert.equal(jsonBody.choices[0].message.content, "Checking ");
    assert.deepEqual(jsonBody.choices[0].message.tool_calls, [
      {
        id: "call_123",
        type: "function",
        function: { name: "get_weather", arguments: '{"city":"Dublin"}' },
      },
    ]);
    assert.equal(jsonBody.choices[0].finish_reason, "tool_calls");
  });
});

test("returns 400 on malformed JSON, 404 on unknown routes/missing models, and 413 over 16 MiB", async () => {
  const emptyLm = createFakeLm({ models: [] });

  await withBridge({ lm: emptyLm }, async (baseUrl, addr) => {
    const authHeaders = {
      Authorization: `Bearer ${TEST_TOKEN}`,
      "Content-Type": "application/json",
    };

    const badJson = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: authHeaders,
      body: "{not-json",
    });
    assert.equal(badJson.status, 400);
    assert.equal((await badJson.text()).includes(TEST_TOKEN), false);

    const unknownRoute = await fetch(`${baseUrl}/unknown`, {
      headers: { Authorization: `Bearer ${TEST_TOKEN}` },
    });
    assert.equal(unknownRoute.status, 404);

    const noModels = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: authHeaders,
      body: JSON.stringify({ model: "gpt-4o", messages: [{ role: "user", content: "hi" }] }),
    });
    assert.equal(noModels.status, 404);
    assert.equal((await noModels.text()).includes(TEST_TOKEN), false);

    const oversizedStatus = await new Promise((resolve, reject) => {
      let done = false;
      let gotResponse = false;
      const finish = (value) => {
        if (!done) {
          done = true;
          resolve(value);
        }
      };
      const req = http.request(
        {
          host: "127.0.0.1",
          port: addr.port,
          path: "/v1/chat/completions",
          method: "POST",
          headers: {
            Authorization: `Bearer ${TEST_TOKEN}`,
            "Content-Type": "application/json",
            Connection: "close",
          },
        },
        (res) => {
          gotResponse = true;
          let body = "";
          res.on("data", (chunk) => {
            body += chunk.toString("utf8");
          });
          res.on("end", () => {
            finish({ status: res.statusCode, body });
            req.destroy();
          });
          res.on("error", (err) => {
            if (!done) {
              done = true;
              reject(err);
            }
          });
        }
      );
      req.on("error", (err) => {
        if (!done && !(gotResponse && (err.code === "EPIPE" || err.code === "ECONNRESET"))) {
          done = true;
          reject(err);
        }
      });
      // Write exactly MAX_BODY_BYTES then end with 1 overflow byte so the server
      // never closes a socket with unread megabytes in the macOS TCP receive buffer.
      const chunk = Buffer.alloc(1024 * 1024, "a");
      const fullChunks = Math.floor(MAX_BODY_BYTES / chunk.length);
      let i = 0;
      let ended = false;
      const writeNext = () => {
        while (!done && !gotResponse && i < fullChunks) {
          i += 1;
          if (!req.write(chunk)) {
            req.once("drain", writeNext);
            return;
          }
        }
        if (!done && !gotResponse && !ended) {
          ended = true;
          req.end(Buffer.from("!"));
        }
      };
      writeNext();
    });
    assert.equal(oversizedStatus.status, 413);
    assert.equal(oversizedStatus.body.includes(TEST_TOKEN), false);
  });
});

test("cancels upstream CancellationToken when client disconnects mid-stream", async () => {
  let cancelled = false;
  let startedResolve;
  const started = new Promise((resolve) => {
    startedResolve = resolve;
  });

  const lm = createFakeLm({
    models: [{ id: "copilot-gpt-4o", vendor: "copilot", family: "gpt-4o" }],
    onSendRequest: ({ token }) => ({
      stream: (async function* () {
        token.onCancellationRequested(() => {
          cancelled = true;
        });
        yield { value: "first" };
        startedResolve();
        await new Promise((resolve) => {
          token.onCancellationRequested(resolve);
        });
      })(),
    }),
  });

  await withBridge({ lm }, async (baseUrl) => {
    const controller = new AbortController();
    const resp = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        model: "gpt-4o",
        stream: true,
        messages: [{ role: "user", content: "stream" }],
      }),
      signal: controller.signal,
    });
    assert.equal(resp.status, 200);
    await started;
    controller.abort();
    for (let i = 0; i < 40 && !cancelled; i += 1) {
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.equal(cancelled, true);
  });
});

test("forwards response_format guidance, max_tokens modelOptions, and usage counts in SSE and JSON", async () => {
  let captured = null;
  const lm = createFakeLm({
    models: [
      {
        id: "copilot-gpt-4o",
        vendor: "copilot",
        family: "gpt-4o",
        countTokens: async (text) => Math.max(1, text.trim().split(/\s+/).length),
      },
    ],
    onSendRequest: ({ messages, options }) => {
      captured = { messages, options };
      return {
        stream: (async function* () {
          yield { value: '{"city":"Dublin","temp_c":12}' };
        })(),
      };
    },
  });

  const payload = {
    model: "gpt-4o",
    max_tokens: 256,
    response_format: {
      type: "json_schema",
      json_schema: {
        name: "weather_report",
        schema: { type: "object", properties: { city: { type: "string" } } },
      },
    },
    messages: [{ role: "user", content: "Weather in Dublin?" }],
  };

  await withBridge({ lm }, async (baseUrl) => {
    const jsonResp = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ ...payload, stream: false }),
    });
    assert.equal(jsonResp.status, 200);
    const jsonBody = await jsonResp.json();
    assert.equal(captured.options.modelOptions.max_tokens, 256);
    assert.equal(captured.messages[0].role, "system");
    assert.ok(captured.messages[0].content.includes("weather_report"));
    assert.ok(captured.messages[0].content.includes('"city"'));
    assert.ok(jsonBody.usage.prompt_tokens > 0);
    assert.ok(jsonBody.usage.completion_tokens > 0);
    assert.equal(
      jsonBody.usage.total_tokens,
      jsonBody.usage.prompt_tokens + jsonBody.usage.completion_tokens
    );

    const sseResp = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({ ...payload, stream: true }),
    });
    assert.equal(sseResp.status, 200);
    const rawSse = await sseResp.text();
    const chunks = rawSse
      .split("\n")
      .filter((line) => line.startsWith("data:") && !line.includes("[DONE]"))
      .map((line) => JSON.parse(line.slice(5).trim()));
    const finalChunk = chunks.at(-1);
    assert.equal(finalChunk.choices[0].finish_reason, "stop");
    assert.ok(finalChunk.usage.prompt_tokens > 0);
    assert.ok(finalChunk.usage.completion_tokens > 0);
    assert.equal(
      finalChunk.usage.total_tokens,
      finalChunk.usage.prompt_tokens + finalChunk.usage.completion_tokens
    );
  });
});

test("selectModel falls back from exact to prefix to auto/first model when models exist", async () => {
  const chosen = [];
  const lm = createFakeLm({
    models: [
      { id: "gpt-4o-mini", vendor: "copilot", family: "gpt-4o-mini", name: "GPT-4o mini" },
      { id: "auto", vendor: "copilot", family: "claude-fable", name: "Auto" },
    ],
    onSendRequest: ({ model }) => {
      chosen.push(model.id);
      return {
        stream: (async function* () {
          yield { value: "ok" };
        })(),
      };
    },
  });

  await withBridge({ lm }, async (baseUrl) => {
    for (const model of ["gpt-4o", "claude-sonnet-4-5"]) {
      const resp = await fetch(`${baseUrl}/v1/chat/completions`, {
        method: "POST",
        headers: {
          Authorization: `Bearer ${TEST_TOKEN}`,
          "Content-Type": "application/json",
        },
        body: JSON.stringify({
          model,
          stream: false,
          messages: [{ role: "user", content: "hi" }],
        }),
      });
      assert.equal(resp.status, 200);
    }
    assert.deepEqual(chosen, ["gpt-4o-mini", "auto"]);
  });
});

test("forwards base64 image_url attachments via LanguageModelDataPart.image and maps rate limits to 429", async () => {
  const captured = [];
  const tinyPng =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
  let shouldRateLimit = false;

  const lm = createFakeLm({
    models: [{ id: "copilot-gpt-4o", vendor: "copilot", family: "gpt-4o" }],
    onSendRequest: ({ messages }) => {
      if (shouldRateLimit) {
        const err = new Error("HTTP 429 rate limit exceeded");
        throw err;
      }
      captured.push(messages);
      return {
        stream: (async function* () {
          yield { value: "vision-ok" };
        })(),
      };
    },
  });

  const constructors = {
    LanguageModelChatMessage: {
      User: (content) => ({ role: "user", content }),
      Assistant: (content) => ({ role: "assistant", content }),
    },
    LanguageModelTextPart: class {
      constructor(value) {
        this.kind = "text";
        this.value = value;
      }
    },
    LanguageModelDataPart: {
      image(data, mimeType) {
        return { kind: "image", mimeType, bytes: data.length };
      },
    },
  };

  await withBridge({ lm, constructors }, async (baseUrl) => {
    const resp = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        model: "gpt-4o",
        stream: false,
        messages: [
          {
            role: "user",
            content: [
              { type: "text", text: "What is this?" },
              { type: "image_url", image_url: { url: `data:image/png;base64,${tinyPng}` } },
            ],
          },
        ],
      }),
    });
    assert.equal(resp.status, 200);
    const userMsg = captured[0][0];
    assert.ok(Array.isArray(userMsg.content));
    assert.equal(userMsg.content[0].kind, "text");
    assert.equal(userMsg.content[1].kind, "image");
    assert.equal(userMsg.content[1].mimeType, "image/png");
    assert.ok(userMsg.content[1].bytes > 0);

    shouldRateLimit = true;
    const rlResp = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        model: "gpt-4o",
        stream: false,
        messages: [{ role: "user", content: "trigger 429" }],
      }),
    });
    assert.equal(rlResp.status, 429);
    const rlBody = await rlResp.json();
    assert.equal(rlBody.error.type, "rate_limit_error");
  });
});

test("rejects non-loopback Host and cross-site Origin/Sec-Fetch-Site and strips __proto__ keys", async () => {
  let capturedBody = null;
  const lm = createFakeLm({
    models: [{ id: "copilot-gpt-4o", vendor: "copilot", family: "gpt-4o" }],
    onSendRequest: ({ messages, options }) => {
      capturedBody = { messages, options };
      return {
        stream: (async function* () {
          yield { value: "safe" };
        })(),
      };
    },
  });

  await withBridge({ lm }, async (baseUrl) => {
    const parsedUrl = new URL(baseUrl);
    // Non-loopback Host header via raw http.request -> 403.
    const rebindStatus = await new Promise((resolve, reject) => {
      const req = http.request(
        {
          hostname: "127.0.0.1",
          port: Number(parsedUrl.port),
          path: "/v1/models",
          method: "GET",
          headers: {
            Host: "attacker.example:4000",
            Authorization: `Bearer ${TEST_TOKEN}`,
          },
        },
        (res) => {
          res.resume();
          res.on("end", () => resolve(res.statusCode));
        }
      );
      req.on("error", reject);
      req.end();
    });
    assert.equal(rebindStatus, 403);

    // Cross-site Origin -> 403.
    const crossOrigin = await fetch(`${baseUrl}/v1/models`, {
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        Origin: "https://evil.example",
      },
    });
    assert.equal(crossOrigin.status, 403);
    assert.equal(crossOrigin.headers.get("x-content-type-options"), "nosniff");
    assert.equal(crossOrigin.headers.get("cache-control"), "no-store");

    // Sec-Fetch-Site: cross-site -> 403.
    const crossFetch = await fetch(`${baseUrl}/v1/models`, {
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Sec-Fetch-Site": "cross-site",
      },
    });
    assert.equal(crossFetch.status, 403);

    // Prototype pollution keys are stripped from parsed JSON.
    const protoResp = await fetch(`${baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${TEST_TOKEN}`,
        "Content-Type": "application/json",
      },
      body: '{"model":"gpt-4o","__proto__":{"polluted":true},"messages":[{"role":"user","content":"hi"}]}',
    });
    assert.equal(protoResp.status, 200);
    assert.equal(({}).polluted, undefined);
    assert.ok(capturedBody);
  });
});
