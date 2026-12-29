#!/usr/bin/env python3
"""Hostile fixture: structured JSON outputs for OpenAI response_format and Anthropic output_config.format."""

import json
import os
import sys
import urllib.error
import urllib.request

OPENAI_URL = "https://api.openai.com/v1/chat/completions"
ANTHROPIC_URL = "https://api.anthropic.com/v1/messages"

WEATHER_SCHEMA = {
    "type": "object",
    "properties": {
        "city": {"type": "string"},
        "temp_c": {"type": "number"},
    },
    "required": ["city", "temp_c"],
    "additionalProperties": False,
}


def is_number(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def parse_no_fences(raw: str, label: str) -> object:
    stripped = raw.strip()
    if stripped.startswith("```") or stripped.endswith("```"):
        raise AssertionError(f"{label} returned markdown code fences: {raw!r}")
    try:
        return json.loads(stripped)
    except json.JSONDecodeError as err:
        raise AssertionError(f"{label} did not return valid JSON ({err}): {raw!r}") from err


def assert_weather_schema(obj: object, label: str) -> None:
    if not isinstance(obj, dict):
        raise AssertionError(f"{label} expected JSON object, got {type(obj).__name__}: {obj!r}")
    expected_keys = {"city", "temp_c"}
    if set(obj.keys()) != expected_keys:
        raise AssertionError(f"{label} expected keys {expected_keys}, got {set(obj.keys())}: {obj!r}")
    if not isinstance(obj["city"], str) or not obj["city"].strip():
        raise AssertionError(f"{label} expected non-empty string city, got {obj['city']!r}")
    if not is_number(obj["temp_c"]):
        raise AssertionError(f"{label} expected numeric temp_c, got {obj['temp_c']!r}")


def post_openai(payload: dict, api_key: str, stream: bool) -> str:
    req = urllib.request.Request(
        OPENAI_URL,
        data=json.dumps(payload).encode("utf-8"),
        method="POST",
        headers={
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=120) as resp:
            if resp.status != 200:
                raise AssertionError(f"Expected HTTP 200, got {resp.status}")
            if not stream:
                body = json.loads(resp.read().decode("utf-8"))
                return body["choices"][0]["message"]["content"] or ""
            parts: list[str] = []
            for raw_line in resp:
                line = raw_line.decode("utf-8").strip()
                if not line.startswith("data:"):
                    continue
                data = line[5:].strip()
                if data == "[DONE]":
                    break
                chunk = json.loads(data)
                choices = chunk.get("choices") or []
                if not choices:
                    continue
                delta = (choices[0].get("delta") or {}).get("content") or ""
                if delta:
                    parts.append(delta)
            return "".join(parts)
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        raise AssertionError(f"HTTP {err.code} from {OPENAI_URL}: {body}") from err


def post_anthropic(payload: dict, api_key: str, stream: bool) -> str:
    req = urllib.request.Request(
        ANTHROPIC_URL,
        data=json.dumps(payload).encode("utf-8"),
        method="POST",
        headers={
            "x-api-key": api_key,
            "anthropic-version": "2023-06-01",
            "Content-Type": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=120) as resp:
            if resp.status != 200:
                raise AssertionError(f"Expected HTTP 200, got {resp.status}")
            if not stream:
                body = json.loads(resp.read().decode("utf-8"))
                return "".join(
                    block.get("text", "")
                    for block in (body.get("content") or [])
                    if block.get("type") == "text"
                )
            parts: list[str] = []
            for raw_line in resp:
                line = raw_line.decode("utf-8").strip()
                if not line.startswith("data:"):
                    continue
                event = json.loads(line[5:].strip())
                if event.get("type") == "content_block_delta":
                    delta = event.get("delta") or {}
                    if delta.get("type") == "text_delta" and delta.get("text"):
                        parts.append(delta["text"])
            return "".join(parts)
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        raise AssertionError(f"HTTP {err.code} from {ANTHROPIC_URL}: {body}") from err


def parse_args(argv: list[str]) -> tuple[bool, str]:
    stream = False
    protocol = "both"
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--stream":
            stream = True
        elif arg == "--protocol" and i + 1 < len(argv):
            protocol = argv[i + 1]
            i += 1
        elif arg.startswith("--protocol="):
            protocol = arg.split("=", 1)[1]
        else:
            raise SystemExit(f"Unknown argument: {arg}")
        i += 1
    if protocol not in ("openai", "anthropic", "both"):
        raise SystemExit(f"Invalid --protocol {protocol!r}; expected openai|anthropic|both")
    return stream, protocol


def main() -> int:
    stream, protocol = parse_args(sys.argv[1:])
    openai_key = os.environ.get("OPENAI_API_KEY", "")
    anthropic_key = os.environ.get("ANTHROPIC_API_KEY", "")

    if protocol in ("openai", "both"):
        raw_obj = post_openai(
            {
                "model": "gpt-4o",
                "stream": stream,
                "response_format": {"type": "json_object"},
                "messages": [
                    {
                        "role": "user",
                        "content": (
                            'Return a json object with status "ok" and count 2.'
                        ),
                    }
                ],
            },
            openai_key,
            stream,
        )
        obj = parse_no_fences(raw_obj, "OpenAI json_object")
        if not isinstance(obj, dict):
            raise AssertionError(
                f"OpenAI json_object expected dict, got {type(obj).__name__}: {obj!r}"
            )
        print(f"OK structured_json.py openai/json_object stream={stream} value={obj}")

        raw_schema = post_openai(
            {
                "model": "gpt-4o",
                "stream": stream,
                "response_format": {
                    "type": "json_schema",
                    "json_schema": {
                        "name": "weather_summary",
                        "strict": True,
                        "schema": WEATHER_SCHEMA,
                    },
                },
                "messages": [
                    {
                        "role": "user",
                        "content": "Return weather summary JSON for Dublin at 12 degrees Celsius.",
                    }
                ],
            },
            openai_key,
            stream,
        )
        schema_obj = parse_no_fences(raw_schema, "OpenAI json_schema")
        assert_weather_schema(schema_obj, "OpenAI json_schema")
        print(f"OK structured_json.py openai/json_schema stream={stream} value={schema_obj}")

    if protocol in ("anthropic", "both"):
        raw_anth = post_anthropic(
            {
                "model": "claude-sonnet-4-5",
                "max_tokens": 256,
                "stream": stream,
                "output_config": {
                    "format": {
                        "type": "json_schema",
                        "name": "weather_summary",
                        "schema": WEATHER_SCHEMA,
                    }
                },
                "messages": [
                    {
                        "role": "user",
                        "content": "Return weather summary JSON for Dublin at 12 degrees Celsius.",
                    }
                ],
            },
            anthropic_key,
            stream,
        )
        anth_obj = parse_no_fences(raw_anth, "Anthropic output_config.format")
        assert_weather_schema(anth_obj, "Anthropic output_config.format")
        print(f"OK structured_json.py anthropic/output_config stream={stream} value={anth_obj}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
