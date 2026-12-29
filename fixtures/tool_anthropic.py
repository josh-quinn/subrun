#!/usr/bin/env python3
"""Hostile fixture: hardcoded-URL Anthropic 2-turn tool_use -> tool_result loop (stdlib only)."""

import json
import os
import sys
import urllib.error
import urllib.request

URL = "https://api.anthropic.com/v1/messages"
FORBIDDEN_MARKUP = ("<tool_call>", "</tool_call>")

ADD_NUMBERS_TOOL = {
    "name": "add_numbers",
    "description": "Add two numbers and return their sum.",
    "input_schema": {
        "type": "object",
        "properties": {
            "a": {"type": "number"},
            "b": {"type": "number"},
        },
        "required": ["a", "b"],
        "additionalProperties": False,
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


def post_anthropic(payload: dict, api_key: str, stream: bool, expect_tool_use: bool) -> dict:
    req = urllib.request.Request(
        URL,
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
                return json.loads(resp.read().decode("utf-8"))
            return collect_stream(resp, expect_tool_use)
    except urllib.error.HTTPError as err:
        body = err.read().decode("utf-8", errors="replace")
        raise AssertionError(f"HTTP {err.code} from {URL}: {body}") from err


def collect_stream(resp, expect_tool_use: bool) -> dict:
    seen_types: list[str] = []
    open_blocks: dict[int, dict] = {}
    finished_blocks: list[tuple[int, dict]] = []
    stop_reason = None
    message_id = ""
    saw_message_start = False
    saw_message_delta = False
    saw_message_stop = False
    saw_tool_start = False
    saw_input_json_delta = False
    saw_tool_stop = False

    for raw_line in resp:
        line = raw_line.decode("utf-8").strip()
        if not line.startswith("data:"):
            continue
        event = json.loads(line[5:].strip())
        etype = event.get("type", "")
        seen_types.append(etype)

        if etype == "message_start":
            if saw_message_start:
                raise AssertionError(f"Duplicate message_start in SSE: {seen_types}")
            saw_message_start = True
            message_id = (event.get("message") or {}).get("id") or ""
        elif etype == "content_block_start":
            if not saw_message_start:
                raise AssertionError(f"content_block_start before message_start: {seen_types}")
            idx = event.get("index", 0)
            block = dict(event.get("content_block") or {})
            if block.get("type") == "tool_use":
                saw_tool_start = True
                block["_partial_json"] = ""
            elif block.get("type") == "text":
                block.setdefault("text", "")
            open_blocks[idx] = block
        elif etype == "content_block_delta":
            idx = event.get("index", 0)
            if idx not in open_blocks:
                raise AssertionError(f"content_block_delta for closed/unknown index {idx}: {seen_types}")
            block = open_blocks[idx]
            delta = event.get("delta") or {}
            dtype = delta.get("type")
            if dtype == "input_json_delta":
                if block.get("type") != "tool_use":
                    raise AssertionError(f"input_json_delta inside {block.get('type')} block")
                saw_input_json_delta = True
                block["_partial_json"] += delta.get("partial_json", "")
            elif dtype == "text_delta":
                if block.get("type") != "text":
                    raise AssertionError(f"text_delta inside {block.get('type')} block")
                chunk = delta.get("text", "")
                assert_no_bridge_markup(chunk, "Anthropic SSE text_delta")
                block["text"] += chunk
        elif etype == "content_block_stop":
            idx = event.get("index", 0)
            if idx not in open_blocks:
                raise AssertionError(f"content_block_stop for closed/unknown index {idx}: {seen_types}")
            block = open_blocks.pop(idx)
            if block.get("type") == "tool_use":
                saw_tool_stop = True
                raw_json = block.pop("_partial_json", "")
                parsed = json.loads(raw_json)
                if not isinstance(parsed, dict):
                    raise AssertionError(f"tool_use partial_json must decode to object: {raw_json!r}")
                block["input"] = parsed
            finished_blocks.append((idx, block))
        elif etype == "message_delta":
            if open_blocks:
                raise AssertionError(f"message_delta before all content_block_stop: {seen_types}")
            saw_message_delta = True
            stop_reason = (event.get("delta") or {}).get("stop_reason")
        elif etype == "message_stop":
            if not saw_message_delta:
                raise AssertionError(f"message_stop before message_delta: {seen_types}")
            saw_message_stop = True

    if not (saw_message_start and saw_message_delta and saw_message_stop):
        raise AssertionError(f"Incomplete Anthropic SSE lifecycle: {seen_types}")
    if open_blocks:
        raise AssertionError(f"Unclosed content blocks at SSE EOF: {open_blocks}")
    if expect_tool_use:
        if not (saw_tool_start and saw_input_json_delta and saw_tool_stop):
            raise AssertionError(
                f"Expected tool_use SSE sequence (start/input_json_delta/stop), saw: {seen_types}"
            )
        if stop_reason != "tool_use":
            raise AssertionError(
                f"Expected SSE stop_reason='tool_use', got {stop_reason!r}; events={seen_types}"
            )

    content = [block for _, block in sorted(finished_blocks, key=lambda item: item[0])]
    return {
        "id": message_id,
        "role": "assistant",
        "content": content,
        "stop_reason": stop_reason,
    }


def main() -> int:
    stream = "--stream" in sys.argv[1:]
    force_tool = "--force-tool" in sys.argv[1:]
    api_key = os.environ.get("ANTHROPIC_API_KEY", "")

    tool_choice = (
        {"type": "tool", "name": "add_numbers"} if force_tool else {"type": "auto"}
    )
    user_message = {
        "role": "user",
        "content": (
            "Compute 17 + 25 strictly by calling the add_numbers tool with "
            "a=17 and b=25. Do not compute it yourself."
        ),
    }

    turn1 = post_anthropic(
        {
            "model": "claude-sonnet-4-5",
            "max_tokens": 512,
            "stream": stream,
            "messages": [user_message],
            "tools": [ADD_NUMBERS_TOOL],
            "tool_choice": tool_choice,
        },
        api_key,
        stream,
        expect_tool_use=True,
    )

    if not turn1.get("id"):
        raise AssertionError(f"Turn 1 missing non-empty id: {turn1!r}")
    if turn1.get("stop_reason") != "tool_use":
        raise AssertionError(
            f"Turn 1 expected stop_reason='tool_use', got {turn1.get('stop_reason')!r}: {turn1!r}"
        )

    blocks1 = turn1.get("content") or []
    tool_blocks = []
    for block in blocks1:
        if block.get("type") == "text":
            assert_no_bridge_markup(block.get("text", ""), "Anthropic turn 1 text")
        elif block.get("type") == "tool_use":
            tool_blocks.append(block)
    if not tool_blocks:
        raise AssertionError(f"Turn 1 returned no tool_use block: {turn1!r}")

    tool_use = tool_blocks[0]
    tool_id = tool_use.get("id") or ""
    if not tool_id:
        raise AssertionError(f"Turn 1 tool_use missing non-empty id: {tool_use!r}")
    if tool_use.get("name") != "add_numbers":
        raise AssertionError(
            f"Turn 1 expected tool_use.name='add_numbers', got {tool_use.get('name')!r}"
        )
    inp = tool_use.get("input")
    if not isinstance(inp, dict):
        raise AssertionError(f"Turn 1 tool_use.input must be an object, got {inp!r}")
    if "a" not in inp or "b" not in inp or not is_number(inp["a"]) or not is_number(inp["b"]):
        raise AssertionError(f"Turn 1 tool_use.input missing numeric a/b: {inp!r}")

    result_str = format_sum(inp["a"], inp["b"])
    if result_str != "42":
        raise AssertionError(f"Unexpected tool inputs a={inp['a']!r}, b={inp['b']!r} -> {result_str}")

    turn2 = post_anthropic(
        {
            "model": "claude-sonnet-4-5",
            "max_tokens": 512,
            "stream": stream,
            "messages": [
                user_message,
                {"role": "assistant", "content": blocks1},
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": tool_id,
                            "content": result_str,
                        }
                    ],
                },
            ],
            "tools": [ADD_NUMBERS_TOOL],
            "tool_choice": {"type": "auto"},
        },
        api_key,
        stream,
        expect_tool_use=False,
    )

    if not turn2.get("id"):
        raise AssertionError(f"Turn 2 missing non-empty id: {turn2!r}")
    final_text = "".join(
        block.get("text", "")
        for block in (turn2.get("content") or [])
        if block.get("type") == "text"
    )
    assert_no_bridge_markup(final_text, "Anthropic turn 2 text")
    if "42" not in final_text:
        raise AssertionError(f"Turn 2 expected '42' in final answer, got {final_text!r}")

    print(
        f"OK tool_anthropic.py stream={stream} force_tool={force_tool} answer={final_text.strip()!r}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
