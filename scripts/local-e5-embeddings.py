#!/usr/bin/env python3
"""Serve a local ONNX multilingual-e5-small model over literal IPv4 loopback."""
import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path

import numpy as np
import onnxruntime as ort
from tokenizers import Tokenizer

MODEL = "multilingual-e5-small"
BILINGUAL = MODEL + "-zh-en-v1"
# Fixed parallel text independent of either retrieval set. Only used for
# the opt-in symmetric Chinese/English model, with a separate cache identity.
ANCHORS = [
    ('请帮我查找相关内容。', 'Please help me find relevant information.'),
    ('这个问题应该如何解决？', 'How should this problem be solved?'),
    ('现有的方案有哪些？', 'What approaches are available?'),
    ('以前有相关的记录吗？', 'Are there any previous records about this?'),
    ('明天的天气如何？', 'What is the weather like tomorrow?'),
    ('我喜欢阅读和运动。', 'I like reading and exercise.'),
    ('回到家后，我吃了一顿晚饭。', 'I had dinner after returning home.'),
    ('图书馆位于学校附近。', 'The library is near the school.'),
]


def load(directory):
    tokenizer = Tokenizer.from_file(str(directory / "tokenizer.json"))
    if hasattr(tokenizer, "compile"):
        # tokenizers 1.x freezes the configured pipeline before batch encoding.
        from tokenizers import Padding, Truncation
        tokenizer.truncation = Truncation(max_length=512)
        tokenizer.padding = Padding(pad_id=1, pad_token="<pad>")
        tokenizer = tokenizer.compile()
    else:
        tokenizer.enable_truncation(max_length=512)
        tokenizer.enable_padding(pad_id=1, pad_token="<pad>")
    opts = ort.SessionOptions()
    opts.intra_op_num_threads = 4
    opts.inter_op_num_threads = 1
    session = ort.InferenceSession(
        str(directory / "model_quantized.onnx"), opts, providers=["CPUExecutionProvider"]
    )

    def embed(texts):
        encoded = tokenizer.encode_batch(texts)
        mask = np.asarray([row.attention_mask for row in encoded], dtype=np.int64)
        inputs = {"input_ids": np.asarray([row.ids for row in encoded], dtype=np.int64),
                  "attention_mask": mask}
        for item in session.get_inputs():
            if item.name == "token_type_ids":
                inputs[item.name] = np.zeros_like(mask)
        hidden = session.run(["last_hidden_state"], inputs)[0]
        pooled = (hidden * mask[:, :, None]).sum(axis=1) / mask.sum(axis=1)[:, None]
        norm = np.linalg.norm(pooled, axis=1, keepdims=True).clip(1e-12)
        return (pooled / norm).tolist()

    anchors = np.array(embed(["query: " + text for pair in ANCHORS for text in pair]))
    center = anchors.mean(axis=0)
    direction = anchors[::2].mean(axis=0) - anchors[1::2].mean(axis=0)
    direction /= max(np.linalg.norm(direction), 1e-12)

    def encode(texts, model=MODEL):
        if model == MODEL:
            return embed(texts)
        # Subtract the shared component and project away the mean translation
        # difference so same-language phrasing has less influence on rank.
        values = np.array(embed(texts)) - center
        values -= np.outer(values @ direction, direction)
        norms = np.linalg.norm(values, axis=1, keepdims=True).clip(1e-12)
        return (values / norms).tolist()

    return encode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model_dir", type=Path)
    parser.add_argument("--port", type=int, default=11435)
    args = parser.parse_args()
    embed = load(args.model_dir)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass  # Keep all inference inputs and query text out of access logs.

        def do_POST(self):
            self.connection.settimeout(5)
            if self.path != "/v1/embeddings":
                self.send_error(404)
                return
            try:
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= 1 << 20:
                    raise ValueError()
                request = json.loads(self.rfile.read(size))
                texts = request["input"]
                if (request["model"] not in (MODEL, BILINGUAL) or not isinstance(texts, list)
                        or not 0 < len(texts) <= 16
                        or not all(isinstance(t, str) and len(t.encode()) <= 8192 for t in texts)):
                    raise ValueError()
            except (TypeError, KeyError, ValueError, TimeoutError):
                self.send_error(400, "Invalid embedding request")
                return
            raw = json.dumps({"model": request["model"], "data": [
                {"index": i, "embedding": v} for i, v in enumerate(embed(texts, request["model"]))
            ]}, allow_nan=False).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            try:
                self.wfile.write(raw)
            except (BrokenPipeError, ConnectionResetError):
                pass

    with HTTPServer(("127.0.0.1", args.port), Handler) as server:
        print(json.dumps({"port": server.server_port, "models": [MODEL, BILINGUAL]}), flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
