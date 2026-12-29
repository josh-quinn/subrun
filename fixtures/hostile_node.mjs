#!/usr/bin/env node
// Hostile fixture: hardcodes https://api.openai.com/v1/chat/completions and ignores OPENAI_BASE_URL.

const URL = "https://api.openai.com/v1/chat/completions";

async function main() {
  const args = process.argv.slice(2);
  const stream = args.includes("--stream");
  const prompt = args.filter((a) => a !== "--stream").join(" ") || "Say hello in one word.";
  const apiKey = process.env.OPENAI_API_KEY ?? "";

  const resp = await fetch(URL, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${apiKey}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      model: "gpt-4o",
      stream,
      messages: [{ role: "user", content: prompt }],
    }),
  });

  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status}: ${await resp.text()}`);
  }

  if (stream) {
    const text = await resp.text();
    let out = "";
    for (const rawLine of text.split("\n")) {
      const line = rawLine.trim();
      if (!line.startsWith("data:")) continue;
      const data = line.slice(5).trim();
      if (data === "[DONE]") break;
      const chunk = JSON.parse(data);
      out += chunk.choices?.[0]?.delta?.content ?? "";
    }
    console.log(out);
  } else {
    const body = await resp.json();
    console.log(body.choices[0].message.content);
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
