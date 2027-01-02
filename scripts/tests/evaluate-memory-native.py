#!/usr/bin/env python3
"""Evaluate both installed ONNX presets and Hash in one offline Memory sidecar.

Run: python scripts/tests/evaluate-memory-native.py <flock-memory> <models-directory>
The directory should contain the two model directories installed by embed-download.
Pass --history-fixture to measure the same questions against synthetic digests.
All notes are isolated in a temporary home. The default cases are synthetic.
"""
import argparse
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
from queue import Empty, Queue
import re
import secrets
import statistics
import subprocess
import tempfile
from threading import Thread
import time
from urllib.parse import urlencode


E5 = "multilingual-e5-small"
BGE = "bge-small-zh-v1.5"
EMBED = "/api/v1/memory/embedding/"
VAULT = "/api/v1/sessiongraph/vault"
WORKSPACE = "/eval/one/api"


def require(ok, detail):
    if not ok:
        raise RuntimeError(str(detail))


@contextmanager
def sidecar(binary, home):
    env = {k: v for k, v in os.environ.items() if not k.startswith("FLOCK_")}
    env["FLOCK_MODULE_TOKEN"] = secrets.token_hex(24)
    with subprocess.Popen(
        [binary, "serve", "--flock-home", home, "--port", "0"],
        env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    ) as process:
        try:
            lines = Queue()
            Thread(target=lambda: lines.put(process.stdout.readline()), daemon=True).start()
            try:
                line = lines.get(timeout=20)
            except Empty as exc:
                raise RuntimeError("Sidecar did not announce readiness within 20s") from exc
            require(line, "Sidecar exited before announcing readiness")
            ready = json.loads(line)
            require(ready["type"] == "ready", ready)

            def request(method, path, data=None):
                connection = HTTPConnection("127.0.0.1", ready["port"], timeout=120)
                try:
                    connection.request(
                        method, path, json.dumps(data).encode() if data is not None else None,
                        {"Authorization": "Bearer " + env["FLOCK_MODULE_TOKEN"],
                         "Content-Type": "application/json"},
                    )
                    response = connection.getresponse()
                    body = response.read()
                    require(response.status == 200, (method, path, response.status, body))
                    return json.loads(body)
                finally:
                    connection.close()

            yield request
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                process.kill()
                raise
        require(process.returncode == 0, f"Sidecar exit {process.returncode}")


def search(request, query, history=False):
    params = {"query": query, "limit": 5}
    if history:
        params.update(workspace=WORKSPACE, history="true")
    response = request("GET", VAULT + "-search?" + urlencode(params))
    require(len(response["notes"]) == min(5, response["total"]), response)
    require(response["truncated"] == (response["total"] > 5), response)
    if history:
        evidence = response["history"]
        require(not evidence.get("degraded") and len(evidence["cards"]) <= 5, evidence)
        require(all(card["workspace"] == WORKSPACE for card in evidence["cards"]), evidence)
    else:
        require("history" not in response, response)
    return response


def elapsed(start):
    return round((time.perf_counter() - start) * 1000, 2)


def configure(request, config):
    start = time.perf_counter()
    status = request("PUT", EMBED + "config", config)
    load_ms = elapsed(start)
    require(status["ready"] and not status["degraded"], status)
    require(status["effective_provider"] == config["provider"], status)
    require(status["effective_model"] == config.get("model", status["model"]), status)
    start = time.perf_counter()
    warm = request("GET", EMBED + "status")
    warm_ms = elapsed(start)
    require(warm["vault"] == status["vault"], warm)
    return status, dict(configure_ms=load_ms, warm_status_ms=warm_ms)


def backfill(request, total, history):
    start = time.perf_counter()
    accepted = request("POST", EMBED + "backfill", {"target": "all" if history else "vault"})
    require(accepted["accepted"] and accepted["vault"] and accepted["history"] == history, accepted)
    while True:
        time.sleep(.1)
        status = request("GET", EMBED + "status")
        require(not status["backfill_error"], status)
        if not (status["vault"]["running"] or status["history"]["running"]):
            for layer in (["vault", "history"] if history else ["vault"]):
                require(status[layer]["embedded"] == total and status[layer]["pending"] == 0, status)
            return elapsed(start)
        require(time.perf_counter() - start < 120, "Backfill did not finish")


def cross_language(query, text):
    # Chinese against English or vice versa, excluding shared identifiers and numbers.
    def tokens(s):
        return set(re.findall(r"[a-z0-9]+|[\u4e00-\u9fff]", s.lower()))

    def has_han(s):
        return bool(re.search(r"[\u4e00-\u9fff]", s))

    return has_han(query) != has_han(text) and tokens(query).isdisjoint(tokens(text))


def scores(ranks):
    return {
        "positives": len(ranks),
        "hit_at_1": ranks.count(1),
        "hit_at_5": sum(bool(rank) for rank in ranks),
        "mrr_at_5": round(sum(1 / rank for rank in ranks if rank) / len(ranks), 4) if ranks else None,
    }


def benchmark(request, corpus, status, history):
    notes = {key: f"{key}\n{body}" for key, body in corpus["notes"]}
    ranks, cross, times = [], [], []
    negatives = false_positives = 0
    history_ranks, history_cross = [], []
    history_false_positives = 0
    for query, expected in corpus["queries"]:
        start = time.perf_counter()
        response = search(request, query, history)
        times.append(elapsed(start))
        meta = response["retrieval"]
        require(meta["mode"] == "hybrid" and not meta.get("degraded_reason"), (query, meta))
        require(meta["provider"] == status["effective_provider"], meta)
        require(meta["model_id"] == status["effective_model"], meta)
        hits = {hit["id"]: hit for hit in response["notes"]}
        if history:
            evidence = response["history"]
            require(evidence["retrieval"] == "hybrid", (query, evidence))
            ids = [hit["sessionId"] for hit in evidence["cards"]]
            require(len(set(ids)) == len(ids) and all(key in notes for key in ids), ids)
            if expected is None:
                history_false_positives += bool(ids)
            else:
                rank = ids.index(expected) + 1 if expected in ids else 0
                history_ranks.append(rank)
                if cross_language(query, notes[expected]):
                    history_cross.append(rank)
        if expected is None:
            negatives += 1
            false_positives += bool(hits)
            continue
        rank = list(hits).index(expected) + 1 if expected in hits else 0
        ranks.append(rank)
        if cross_language(query, notes[expected]):
            if rank:
                score = hits[expected]["score_breakdown"]
                require(score["lexical_rank"] is None and score["semantic_score"] is not None,
                        (query, expected, score))
            cross.append(rank)
    result = {
        **scores(ranks), "cross_language_zero_overlap": scores(cross),
        "false_positives": false_positives, "negatives": negatives,
        "median_ms": round(statistics.median(times), 2),
        "p95_ms": sorted(times)[(95 * len(times) + 99) // 100 - 1],
    }
    if history:
        result["history"] = {
            **scores(history_ranks), "cross_language_zero_overlap": scores(history_cross),
            "false_positives": history_false_positives, "negatives": negatives,
        }
    return result


def evaluate(request, home, models, corpus, history):
    notes = dict(corpus["notes"])
    require(notes and corpus["queries"], "Expected a non-empty set of notes and queries")
    require(len(notes) == len(corpus["notes"]), "Note IDs must be unique")
    for query, key in corpus["queries"]:
        require(key is None or key in notes, f"Unknown target {key} for {query}")
    for key, body in corpus["notes"]:
        request("POST", VAULT, {"id": key, "scope": "global", "type": "project",
                                "title": key, "content": body})
    total = len(corpus["notes"])
    results = {}
    probe = next((query for query, key in corpus["queries"] if key and
                  cross_language(query, f"{key}\n{notes[key]}")), corpus["queries"][0][0])
    first, body = corpus["notes"][0]
    exact = f"{first}\n{body}"
    configs = {
        "hash": {"provider": "hash", "dimensions": 384},
        E5: {"provider": "onnx", "model": E5, "local_model_dir": str(models / E5)},
        E5 + "-raw": {"provider": "onnx", "model": E5, "bilingual_calibration": False},
        BGE: {"provider": "onnx", "model": BGE, "local_model_dir": str(models / BGE)},
    }
    for name, config in configs.items():
        if history:
            config["history_workspaces"] = [WORKSPACE]
        status, timings = configure(request, config)
        require(status["bilingual_calibration"] == (name == E5), status)
        require(status["vault"]["pending"] == total and status["vault"]["embedded"] == 0, status)
        empty = search(request, probe, history)
        require(empty["retrieval"]["mode"] == "lexical_fallback", empty)
        if history:
            require(status["history"]["pending"] == total, status)
            require(empty["history"]["retrieval"] == "default", empty)
        timings["backfill_ms"] = backfill(request, total, history)
        warm = search(request, probe, history)
        paused = request("PUT", EMBED + "config", {"enabled": False})
        require(not paused["ready"] and paused["effective_provider"] == "none", paused)
        require(paused["vault"]["embedded"] == total and not paused["vault"]["pending"], paused)
        lexical = search(request, probe, history)
        if history:
            require(paused["history"]["embedded"] == total, paused)
            require(lexical["history"]["retrieval"] == "default", lexical)
        require(lexical["retrieval"]["mode"] == "lexical_fallback" and
                lexical["retrieval"]["degraded_reason"] == "disabled", lexical)
        resumed = request("PUT", EMBED + "config", {"enabled": True})
        require(resumed["ready"] and resumed["vault"]["embedded"] == total, resumed)
        require(search(request, probe, history) == warm, f"{name}: ranking changed after resume")
        if name == E5:
            calibrated = warm
        if name == "hash":
            hash_hit = search(request, exact)["notes"][0]
            require(hash_hit["id"] == first and hash_hit["score_breakdown"]["semantic_score"], hash_hit)
        results[name] = {
            "minimum_cosine": status["minimum_cosine"],
            "bilingual_calibration": status["bilingual_calibration"], **timings,
            **benchmark(request, corpus, status, history),
        }

    # Switching from BGE to an unavailable E5 must use the matching 384d Hash
    # space, then switching back must immediately restore the prior E5 vectors.
    missing = home / "missing-model"
    missing.mkdir()
    degraded = request("PUT", EMBED + "config", {**configs[E5], "local_model_dir": str(missing)})
    require(degraded["degraded"] and degraded["effective_provider"] == "hash", degraded)
    fallback = search(request, probe, history)
    if history:
        require(fallback["history"]["retrieval"] == "hybrid", fallback)
    require(fallback["retrieval"]["provider"] == "hash", fallback)
    require(fallback["retrieval"].get("degraded_reason"), fallback)
    require(fallback["retrieval"]["mode"] == "hybrid", fallback)
    require(degraded["vault"]["embedded"] == total, degraded)
    require(search(request, exact)["notes"][0] == hash_hit, "Fallback used a different vector space")
    restored, timings = configure(request, configs[E5])
    require(restored["vault"]["embedded"] == total, restored)
    require(search(request, probe, history) == calibrated, "E5 ranking changed across model switch")
    results["recovery"] = {"hash_fallback": True, "restored": E5, **timings}
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("flock_memory", type=Path)
    parser.add_argument("models", type=Path)
    parser.add_argument("--history-fixture", type=Path, help="Built retrieval_fixture example binary")
    parser.add_argument("--cases", type=Path,
                        default=Path(__file__).with_name("memory-retrieval-heldout.json"))
    args = parser.parse_args()
    corpus = json.loads(args.cases.read_bytes())
    with tempfile.TemporaryDirectory(prefix="flock-native-") as tmp:
        home = Path(tmp) / "home"
        if args.history_fixture:
            env = {k: v for k, v in os.environ.items() if not k.startswith("FLOCK_")}
            subprocess.run([args.history_fixture.resolve(), home], check=True, env=env,
                           input=json.dumps(corpus["notes"]).encode(), timeout=60)
        else:
            home.mkdir()
        with sidecar(args.flock_memory.resolve(), home) as request:
            result = evaluate(request, home, args.models.resolve(), corpus, bool(args.history_fixture))
    print(json.dumps(result, indent=2))
    # Only the two bundled corpora have a known cross-language baseline.
    if args.cases.resolve() in (Path(__file__).with_name(f"memory-retrieval-{suffix}.json").resolve()
                                for suffix in ("cases", "heldout")):
        calibrated = result[E5]
        raw = result[E5 + "-raw"]
        require(calibrated["cross_language_zero_overlap"]["hit_at_1"] >
                raw["cross_language_zero_overlap"]["hit_at_1"], "E5 cross-language recall regressed")
        require(calibrated["false_positives"] < raw["false_positives"],
                "Calibration did not reduce false positives")


if __name__ == "__main__":
    main()
