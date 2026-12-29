#!/usr/bin/env python3
"""Hostile fixture: hardcoded-URL OpenAI 2-turn tool-calling loop (stdlib only)."""

import json
import os
import sys
import urllib.error
import urllib.request

URL = "https://api.openai.com/v1/chat/completions"
FORBIDDEN_MARKUP = ("<tool_call>", "</tool_call>")

ADD_NUMBERS_TOOL = {
    "type": "function",
    "function": {
        "name": "add_numbers",
        "description": "Add two numbers and return their sum.",
        "parameters": {
            "type": "object",
            "properties": {
                "a": {"type": "number"},
                "b": {"type": "number"},
            },
            "required": ["a", "b"],
            "additionalProperties": False,
        },
    },
}


def assert_no_bridge_markup(text: str, label: str) -> None:
    for marker in FORBIDDEN_MARKUP:
        if marker in text:
            raise AssertionError(f"{label} leaked bridge markup {marker!r}: {text!r}")


def is_number(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def format_sum(a: float | int, b: float | int) -> str:
    total = a + b
    if isinstance(total, float) and total.is_integer():
        return str(int(total))
    return str(total)


def post_openai(payload: dict, api_key: str, stream: bool) -> dict:
    req = urllib.request.Request(
        URL,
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
                return json.loads(resp.read().decode("utf-8"))
            return collect_stream(resp)
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        raise AssertionError(f"HTTP {err.code} from {URL}: {body}") from err


def collect_stream(resp) -> dict:
    response_id = ""
    content_parts: list[str] = []
    tool_calls: dict[int, dict] = {}
    finish_reason = None

    for raw_line in resp:
        line = raw_line.decode("utf-8").strip()
        if not line.startswith("data:"):
            continue
        data = line[5:].strip()
        if data == "[DONE]":
            break
        chunk = json.loads(data)
        if not response_id and chunk.get("id"):
            response_id = chunk["id"]
        choices = chunk.get("choices") or []
        if not choices:
            continue
        choice = choices[0]
        if choice.get("finish_reason") is not None:
            finish_reason = choice["finish_reason"]
        delta = choice.get("delta") or {}
        if delta.get("content"):
            content_parts.append(delta["content"])
        for tc in delta.get("tool_calls") or []:
            idx = tc.get("index", 0)
            slot = tool_calls.setdefault(
                idx,
                {
                    "id": "",
                    "type": "function",
                    "function": {"name": "", "arguments": ""},
                },
            )
            if tc.get("id"):
                slot["id"] = tc["id"]
            if tc.get("type"):
                slot["type"] = tc["type"]
            fn = tc.get("function") or {}
            if fn.get("name"):
                slot["function"]["name"] += fn["name"]
            if fn.get("arguments"):
                slot["function"]["arguments"] += fn["arguments"]

    ordered_calls = [tool_calls[idx] for idx in sorted(tool_calls)]
    return {
        "id": response_id,
        "choices": [
            {
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "".join(content_parts) if content_parts else None,
                    "tool_calls": ordered_calls,
                },
                "finish_reason": finish_reason,
            }
        ],
    }


def main() -> int:
    stream = "--stream" in sys.argv[1:]
    force_tool = "--force-tool" in sys.argv[1:]
    api_key = os.environ.get("OPENAI_API_KEY", "")

    tool_choice: object = (
        {"type": "function", "function": {"name": "add_numbers"}}
        if force_tool
        else "auto"
    )
    user_message = {
        "role": "user",
        "content": (
            "Compute 17 + 25 strictly by calling the add_numbers tool with "
            "a=17 and b=25. Do not compute it yourself."
        ),
    }

    turn1 = post_openai(
        {
            "model": "gpt-4o",
            "stream": stream,
            "messages": [user_message],
            "tools": [ADD_NUMBERS_TOOL],
            "tool_choice": tool_choice,
        },
        api_key,
        stream,
    )

    if not turn1.get("id"):
        raise AssertionError(f"Turn 1 missing non-empty id: {turn1!r}")
    choice1 = turn1["choices"][0]
    if choice1.get("finish_reason") != "tool_calls":
        raise AssertionError(
            f"Turn 1 expected finish_reason='tool_calls', got {choice1.get('finish_reason')!r}: {turn1!r}"
        )

    msg1 = choice1["message"]
    content1 = msg1.get("content") or ""
    assert_no_bridge_markup(content1, "OpenAI turn 1 content")

    calls = msg1.get("tool_calls") or []
    if not calls:
        raise AssertionError(f"Turn 1 returned empty tool_calls: {turn1!r}")

    tool_call = calls[0]
    tc_id = tool_call.get("id") or ""
    if not tc_id:
        raise AssertionError(f"Turn 1 tool_call missing non-empty id: {tool_call!r}")
    fn = tool_call.get("function") or {}
    if fn.get("name") != "add_numbers":
        raise AssertionError(
            f"Turn 1 expected function.name='add_numbers', got {fn.get('name')!r}"
        )
    args = json.loads(fn.get("arguments", ""))
    if not isinstance(args, dict):
        raise AssertionError(f"Turn 1 arguments must be a JSON object, got {args!r}")
    if "a" not in args or "b" not in args or not is_number(args["a"]) or not is_number(args["b"]):
        raise AssertionError(f"Turn 1 arguments missing numeric a/b: {args!r}")

    result_str = format_sum(args["a"], args["b"])
    if result_str != "42":
        raise AssertionError(f"Unexpected tool inputs a={args['a']!r}, b={args['b']!r} -> {result_str}")

    assistant_msg = {
        "role": "assistant",
        "content": msg1.get("content"),
        "tool_calls": calls,
    }
    tool_msg = {
        "role": "tool",
        "tool_call_id": tc_id,
        "content": result_str,
    }

    turn2 = post_openai(
        {
            "model": "gpt-4o",
            "stream": stream,
            "messages": [user_message, assistant_msg, tool_msg],
            "tools": [ADD_NUMBERS_TOOL],
            "tool_choice": "auto",
        },
        api_key,
        stream,
    )

    if not turn2.get("id"):
        raise AssertionError(f"Turn 2 missing non-empty id: {turn2!r}")
    final_content = turn2["choices"][0]["message"].get("content") or ""
    assert_no_bridge_markup(final_content, "OpenAI turn 2 content")
    if "42" not in final_content:
        raise AssertionError(f"Turn 2 expected '42' in final answer, got {final_content!r}")

    print(f"OK tool_openai.py stream={stream} force_tool={force_tool} answer={final_content.strip()!r}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
