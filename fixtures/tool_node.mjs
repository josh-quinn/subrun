#!/usr/bin/env node
// Hostile fixture: hardcoded-URL Node ESM OpenAI 2-turn tool-calling loop (stdlib only).

const URL = "https://api.openai.com/v1/chat/completions";
const FORBIDDEN_MARKUP = ["<tool_call>", "</tool_call>"];

const ADD_NUMBERS_TOOL = {
  type: "function",
  function: {
    name: "add_numbers",
    description: "Add two numbers and return their sum.",
    parameters: {
      type: "object",
      properties: {
        a: { type: "number" },
        b: { type: "number" },
      },
      required: ["a", "b"],
      additionalProperties: false,
    },
  },
};

function assertNoBridgeMarkup(text, label) {
  for (const marker of FORBIDDEN_MARKUP) {
    if (text.includes(marker)) {
      throw new Error(`${label} leaked bridge markup ${JSON.stringify(marker)}: ${JSON.stringify(text)}`);
    }
  }
}

function isNumber(value) {
  return typeof value === "number" && Number.isFinite(value);
}

function formatSum(a, b) {
  const total = a + b;
  return Number.isInteger(total) ? String(total) : String(total);
}

function collectStream(text) {
  let responseId = "";
  let finishReason = null;
  let content = "";
  const toolCalls = new Map();

  for (const rawLine of text.split("\n")) {
    const line = rawLine.trim();
    if (!line.startsWith("data:")) continue;
    const data = line.slice(5).trim();
    if (data === "[DONE]") break;
    const chunk = JSON.parse(data);
    if (!responseId && chunk.id) {
      responseId = chunk.id;
    }
    const choices = chunk.choices ?? [];
    if (choices.length === 0) continue;
    const choice = choices[0];
    if (choice.finish_reason !== undefined && choice.finish_reason !== null) {
      finishReason = choice.finish_reason;
    }
    const delta = choice.delta ?? {};
    if (delta.content) {
      content += delta.content;
    }
    for (const tc of delta.tool_calls ?? []) {
      const idx = tc.index ?? 0;
      if (!toolCalls.has(idx)) {
        toolCalls.set(idx, {
          id: "",
          type: "function",
          function: { name: "", arguments: "" },
        });
      }
      const slot = toolCalls.get(idx);
      if (tc.id) slot.id = tc.id;
      if (tc.type) slot.type = tc.type;
      const fn = tc.function ?? {};
      if (fn.name) slot.function.name += fn.name;
      if (fn.arguments) slot.function.arguments += fn.arguments;
    }
  }

  const orderedCalls = [...toolCalls.keys()].sort((x, y) => x - y).map((k) => toolCalls.get(k));
  return {
    id: responseId,
    choices: [
      {
        index: 0,
        message: {
          role: "assistant",
          content: content.length > 0 ? content : null,
          tool_calls: orderedCalls,
        },
        finish_reason: finishReason,
      },
    ],
  };
}

async function postOpenAi(payload, apiKey, stream) {
  const resp = await fetch(URL, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${apiKey}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify(payload),
  });
  if (resp.status !== 200) {
    throw new Error(`Expected HTTP 200, got ${resp.status}: ${await resp.text()}`);
  }
  if (!stream) {
    return resp.json();
  }
  return collectStream(await resp.text());
}

async function main() {
  const args = process.argv.slice(2);
  const stream = args.includes("--stream");
  const forceTool = args.includes("--force-tool");
  const apiKey = process.env.OPENAI_API_KEY ?? "";

  const toolChoice = forceTool
    ? { type: "function", function: { name: "add_numbers" } }
    : "auto";
  const userMessage = {
    role: "user",
    content:
      "Compute 17 + 25 strictly by calling the add_numbers tool with a=17 and b=25. Do not compute it yourself.",
  };

  const turn1 = await postOpenAi(
    {
      model: "gpt-4o",
      stream,
      messages: [userMessage],
      tools: [ADD_NUMBERS_TOOL],
      tool_choice: toolChoice,
    },
    apiKey,
    stream,
  );

  if (!turn1.id) {
    throw new Error(`Turn 1 missing non-empty id: ${JSON.stringify(turn1)}`);
  }
  const choice1 = turn1.choices[0];
  if (choice1.finish_reason !== "tool_calls") {
    throw new Error(
      `Turn 1 expected finish_reason='tool_calls', got ${JSON.stringify(choice1.finish_reason)}: ${JSON.stringify(turn1)}`,
    );
  }
  const msg1 = choice1.message;
  assertNoBridgeMarkup(msg1.content ?? "", "Node OpenAI turn 1 content");

  const calls = msg1.tool_calls ?? [];
  if (calls.length === 0) {
    throw new Error(`Turn 1 returned empty tool_calls: ${JSON.stringify(turn1)}`);
  }
  const toolCall = calls[0];
  if (!toolCall.id) {
    throw new Error(`Turn 1 tool_call missing non-empty id: ${JSON.stringify(toolCall)}`);
  }
  if (toolCall.function?.name !== "add_numbers") {
    throw new Error(
      `Turn 1 expected function.name='add_numbers', got ${JSON.stringify(toolCall.function?.name)}`,
    );
  }
  const parsedArgs = JSON.parse(toolCall.function.arguments);
  if (!parsedArgs || typeof parsedArgs !== "object" || Array.isArray(parsedArgs)) {
    throw new Error(`Turn 1 arguments must be a JSON object, got ${JSON.stringify(parsedArgs)}`);
  }
  if (!isNumber(parsedArgs.a) || !isNumber(parsedArgs.b)) {
    throw new Error(`Turn 1 arguments missing numeric a/b: ${JSON.stringify(parsedArgs)}`);
  }

  const resultStr = formatSum(parsedArgs.a, parsedArgs.b);
  if (resultStr !== "42") {
    throw new Error(`Unexpected tool inputs a=${parsedArgs.a}, b=${parsedArgs.b} -> ${resultStr}`);
  }

  const assistantMsg = {
    role: "assistant",
    content: msg1.content,
    tool_calls: calls,
  };
  const toolMsg = {
    role: "tool",
    tool_call_id: toolCall.id,
    content: resultStr,
  };

  const turn2 = await postOpenAi(
    {
      model: "gpt-4o",
      stream,
      messages: [userMessage, assistantMsg, toolMsg],
      tools: [ADD_NUMBERS_TOOL],
      tool_choice: "auto",
    },
    apiKey,
    stream,
  );

  if (!turn2.id) {
    throw new Error(`Turn 2 missing non-empty id: ${JSON.stringify(turn2)}`);
  }
  const finalContent = turn2.choices[0].message.content ?? "";
  assertNoBridgeMarkup(finalContent, "Node OpenAI turn 2 content");
  if (!finalContent.includes("42")) {
    throw new Error(`Turn 2 expected '42' in final answer, got ${JSON.stringify(finalContent)}`);
  }

  console.log(
    `OK tool_node.mjs stream=${stream} force_tool=${forceTool} answer=${JSON.stringify(finalContent.trim())}`,
  );
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
