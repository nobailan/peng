"""A scripted OpenAI-compatible SSE server, for testing the agent loop offline.

It answers the first request with a tool call, the second with another tool
call, and the third with plain text. That exercises streaming assembly,
parallel-safe tool dispatch, and the finish path without spending a token.

    python scripts/mock_llm.py --port 8899
    PENG_API_KEY=x PENG_BASE_URL=http://127.0.0.1:8899 PENG_MODEL=mock \
        ./target/debug/peng.exe "write 42 to answer.txt then cat it"
"""

import argparse
import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

STATE = {"turns": 0}
LOCK = threading.Lock()


def sse(obj):
    return f"data: {json.dumps(obj, ensure_ascii=False)}\n\n"


def tool_chunk(index, call_id=None, name=None, args=None):
    fn = {}
    if name is not None:
        fn["name"] = name
    if args is not None:
        fn["arguments"] = args
    call = {"index": index}
    if call_id:
        call["id"] = call_id
        call["type"] = "function"
    if fn:
        call["function"] = fn
    return sse({"choices": [{"index": 0, "delta": {"tool_calls": [call]}}]})


def text_chunk(text):
    return sse({"choices": [{"index": 0, "delta": {"content": text}}]})


def finish(reason):
    return sse({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]})


USAGE = sse(
    {
        "choices": [],
        "usage": {
            "prompt_tokens": 2400,
            "completion_tokens": 60,
            "prompt_cache_hit_tokens": 2048,
            "prompt_cache_miss_tokens": 352,
        },
    }
)


def script_for(turn):
    """Return a list of SSE frames for the given turn (1-based)."""
    if turn == 1:
        # Split the arguments across two frames to prove increment assembly.
        return [
            tool_chunk(0, "call_1", "write", '{"path":"answer.txt",'),
            tool_chunk(0, args='"content":"42\\n"}'),
            finish("tool_calls"),
            USAGE,
        ]
    if turn == 2:
        return [
            tool_chunk(0, "call_2", "bash", '{"command":"cat answer.txt"}'),
            finish("tool_calls"),
            USAGE,
        ]
    return [
        text_chunk("Wrote 42 to answer.txt and read it back."),
        finish("stop"),
        USAGE,
    ]


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        body = json.loads(raw or b"{}")

        with LOCK:
            STATE["turns"] += 1
            turn = STATE["turns"]

        frames = script_for(turn)
        payload = "".join(frames) + "data: [DONE]\n\n"
        data = payload.encode("utf-8")

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

        # Dump what the harness asked for, so prefix stability is observable.
        if turn == 1:
            tools = body.get("tools") or []
            sys_msg = next((m for m in body.get("messages", []) if m.get("role") == "system"), {})
            print(
                f"[mock] turn 1: tools={len(tools)} "
                f"schema_bytes={len(json.dumps(tools))} "
                f"system_chars={len(sys_msg.get('content', ''))} "
                f"model={body.get('model')}",
                flush=True,
            )
        else:
            roles = [m.get("role") for m in body.get("messages", [])]
            print(f"[mock] turn {turn}: messages={len(roles)} roles={roles}", flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8899)
    args = ap.parse_args()
    srv = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"[mock] listening on http://127.0.0.1:{args.port}", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
