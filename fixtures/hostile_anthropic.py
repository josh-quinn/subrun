#!/usr/bin/env python3
"""Hostile fixture: hardcodes https://api.anthropic.com/v1/messages and ignores ANTHROPIC_BASE_URL."""

import json
import os
import sys
import urllib.request

URL = "https://api.anthropic.com/v1/messages"


def main() -> int:
    stream = "--stream" in sys.argv[1:]
    prompt = " ".join(arg for arg in sys.argv[1:] if arg != "--stream") or "Say hello in one word."
    api_key = os.environ.get("ANTHROPIC_API_KEY", "")

    payload = json.dumps(
        {
            "model": "claude-sonnet-4-5",
            "max_tokens": 256,
            "stream": stream,
            "messages": [{"role": "user", "content": prompt}],
        }
    ).encode("utf-8")

    req = urllib.request.Request(
        URL,
        data=payload,
        method="POST",
        headers={
            "x-api-key": api_key,
            "anthropic-version": "2023-06-01",
            "Content-Type": "application/json",
        },
    )

    with urllib.request.urlopen(req, timeout=60) as resp:
        if stream:
            for raw_line in resp:
                line = raw_line.decode("utf-8").strip()
                if not line.startswith("data:"):
                    continue
                event = json.loads(line[5:].strip())
                if event.get("type") == "content_block_delta":
                    text = event.get("delta", {}).get("text", "")
                    if text:
                        sys.stdout.write(text)
                        sys.stdout.flush()
            sys.stdout.write("\n")
        else:
            body = json.loads(resp.read().decode("utf-8"))
            text = "".join(
                block.get("text", "")
                for block in body.get("content", [])
                if block.get("type") == "text"
            )
            print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
