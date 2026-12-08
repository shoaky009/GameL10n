"""Extract a minimal deterministic replay script from a committed GameL10n adaptation session.

Purpose & boundary:
- Extracts only assistant tool-call turns (stripping encrypted reasoning, tool outputs,
  and uncommitted tail bytes beyond session.json's historyStorage.bytes).
- Output conforms to crates/core/tests/adaptation_replay/harness.rs (schemaVersion=1)
  for offline host regression testing; it does NOT benchmark real model quality or Token savings.
"""
import argparse
import json
from pathlib import Path
import sys


def load_committed_messages(session_dir: Path):
    session_path = session_dir / "session.json"
    if not session_path.is_file():
        raise FileNotFoundError(f"missing session.json in {session_dir}")
    session = json.loads(session_path.read_text(encoding="utf-8"))
    storage = session.get("historyStorage")
    if isinstance(storage, dict) and isinstance(storage.get("bytes"), int):
        history_path = session_dir / "session-history.jsonl"
        if not history_path.is_file():
            raise FileNotFoundError(f"missing session-history.jsonl in {session_dir}")
        limit = max(0, storage["bytes"])
        with history_path.open("rb") as stream:
            raw = stream.read(limit)
        messages = []
        for line in raw.decode("utf-8").splitlines():
            line = line.strip()
            if line:
                messages.append(json.loads(line))
        return messages
    embedded = session.get("messages")
    if isinstance(embedded, list):
        return embedded
    raise ValueError("session.json has neither historyStorage nor embedded messages")


def parse_call(call_id: str, name: str, raw_args):
    entry = {"id": call_id, "name": name}
    if isinstance(raw_args, dict):
        entry["arguments"] = raw_args
        return entry
    if isinstance(raw_args, str):
        text = raw_args.strip()
        if not text:
            entry["arguments"] = {}
            return entry
        try:
            parsed = json.loads(text)
            if isinstance(parsed, dict):
                entry["arguments"] = parsed
                return entry
        except json.JSONDecodeError:
            pass
        entry["rawArguments"] = raw_args
        return entry
    entry["arguments"] = {}
    return entry


def extract_turn(message: dict):
    """Extract (detected_protocol, turn_dict) from one assistant message, or None."""
    if message.get("role") != "assistant":
        return None
    calls = []
    text_parts = []
    detected = None

    provider_data = message.get("providerData")
    if isinstance(provider_data, list):
        detected = "Responses"
        for item in provider_data:
            if not isinstance(item, dict):
                continue
            item_type = item.get("type")
            if item_type == "function_call":
                call_id = item.get("call_id") or item.get("id") or ""
                name = item.get("name") or ""
                if call_id and name:
                    calls.append(parse_call(call_id, name, item.get("arguments", "{}")))
            elif item_type == "message":
                for part in item.get("content") or []:
                    if isinstance(part, dict) and isinstance(part.get("text"), str):
                        text_parts.append(part["text"])
    elif isinstance(message.get("tool_calls"), list):
        detected = "ChatCompletions"
        for item in message["tool_calls"]:
            if not isinstance(item, dict):
                continue
            fn = item.get("function") or {}
            call_id = item.get("id") or ""
            name = fn.get("name") or ""
            if call_id and name:
                calls.append(parse_call(call_id, name, fn.get("arguments", "{}")))
        if isinstance(message.get("content"), str) and message["content"].strip():
            text_parts.append(message["content"].strip())
    elif isinstance(message.get("toolCalls"), list):
        detected = "ChatCompletions"
        for item in message["toolCalls"]:
            if not isinstance(item, dict):
                continue
            call_id = item.get("id") or ""
            name = item.get("name") or ""
            if call_id and name:
                calls.append(parse_call(call_id, name, item.get("arguments", "{}")))
        if isinstance(message.get("content"), str) and message["content"].strip():
            text_parts.append(message["content"].strip())
    elif isinstance(message.get("content"), str) and message["content"].strip():
        detected = "ChatCompletions"
        text_parts.append(message["content"].strip())

    if not calls and not text_parts:
        return None

    turn = {
        "usage": {"inputTokens": 2000, "outputTokens": 120, "cachedTokens": 0},
        "calls": calls,
    }
    if text_parts:
        joined = "\n".join(text_parts).strip()
        if joined:
            turn["text"] = joined[:400]
    return detected or "ChatCompletions", turn


def build_replay(messages, *, purpose: str, protocol_override: str, from_turn: int, to_turn, max_turns):
    turns = []
    seen_call_batches = set()
    detected_protocol = None

    for msg in messages:
        extracted = extract_turn(msg)
        if extracted is None:
            continue
        proto, turn = extracted
        if detected_protocol is None:
            detected_protocol = proto
        # Deduplicate turns duplicated verbatim across compaction segment tails.
        batch_key = tuple((c["id"], c["name"]) for c in turn["calls"])
        if batch_key:
            if batch_key in seen_call_batches:
                continue
            seen_call_batches.add(batch_key)
        turns.append(turn)

    start_idx = max(0, from_turn - 1)
    end_idx = len(turns) if to_turn is None else min(len(turns), to_turn)
    selected = turns[start_idx:end_idx]
    if max_turns is not None:
        selected = selected[: max(0, max_turns)]

    protocol = detected_protocol or "ChatCompletions"
    if protocol_override != "auto":
        protocol = protocol_override

    return {
        "schemaVersion": 1,
        "purpose": purpose,
        "protocol": protocol,
        "turns": selected,
    }


def main():
    parser = argparse.ArgumentParser(
        description="Extract a minimal deterministic replay script from a GameL10n adaptation session."
    )
    parser.add_argument("--project", required=True, help="GameL10n project directory containing adaptation/current/")
    parser.add_argument("--output", required=True, help="Output JSON path, or '-' for stdout")
    parser.add_argument(
        "--purpose",
        default="Deterministic host regression replay extracted from committed session history.",
        help="Short regression purpose recorded in the script.",
    )
    parser.add_argument(
        "--protocol",
        choices=("auto", "ChatCompletions", "Responses"),
        default="auto",
        help="Replay wire protocol (default: auto-detect from session).",
    )
    parser.add_argument("--from-turn", type=int, default=1, help="1-based start assistant turn (inclusive)")
    parser.add_argument("--to-turn", type=int, default=None, help="1-based end assistant turn (inclusive)")
    parser.add_argument("--max-turns", type=int, default=None, help="Optional maximum number of turns to emit")
    args = parser.parse_args()

    session_dir = Path(args.project) / "adaptation" / "current"
    messages = load_committed_messages(session_dir)
    replay = build_replay(
        messages,
        purpose=args.purpose,
        protocol_override=args.protocol,
        from_turn=args.from_turn,
        to_turn=args.to_turn,
        max_turns=args.max_turns,
    )
    rendered = json.dumps(replay, ensure_ascii=False, indent=2) + "\n"
    if args.output == "-":
        sys.stdout.write(rendered)
    else:
        out_path = Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(rendered, encoding="utf-8")
        print(
            f"Extracted {len(replay['turns'])} {replay['protocol']} turn(s) -> {out_path}",
            file=sys.stderr,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
