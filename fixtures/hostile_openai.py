#!/usr/bin/env python3
"""Hostile fixture: hardcodes https://api.openai.com/v1/chat/completions and ignores OPENAI_BASE_URL."""

import json
import os
import sys
import urllib.request

URL = "https://api.openai.com/v1/chat/completions"


def main() -> int:
    stream = "--stream" in sys.argv[1:]
    prompt = " ".join(arg for arg in sys.argv[1:] if arg != "--stream") or "Say hello in one word."
    api_key = os.environ.get("OPENAI_API_KEY", "")

    payload = json.dumps(
        {
            "model": "gpt-4o",
            "stream": stream,
            "messages": [{"role": "user", "content": prompt}],
        }
    ).encode("utf-8")

    req = urllib.request.Request(
        URL,
        data=payload,
        method="POST",
        headers={
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
        },
    )

    with urllib.request.urlopen(req, timeout=60) as resp:
        if stream:
            for raw_line in resp:
                line = raw_line.decode("utf-8").strip()
                if not line.startswith("data:"):
                    continue
                data = line[5:].strip()
                if data == "[DONE]":
                    break
                chunk = json.loads(data)
                delta = chunk["choices"][0].get("delta", {}).get("content", "")
                if delta:
                    sys.stdout.write(delta)
                    sys.stdout.flush()
            sys.stdout.write("\n")
        else:
            body = json.loads(resp.read().decode("utf-8"))
            print(body["choices"][0]["message"]["content"])
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
