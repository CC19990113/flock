"""Offline joint room checks. Run from a full clone after installing JS dependencies.

    python scripts/test_room_integration.py
    python scripts/test_room_integration.py --only demo
    python scripts/test_room_integration.py --only full-default full-bundled adapters

The extended suites report *all* failures, including platform-specific baseline
failures. Each invocation writes fresh logs and a summary under target/rooms.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import uuid


ROOT = Path(__file__).resolve().parents[1]
HUB = ROOT / "crates/flock-hub/tests"
DESKTOP = ROOT / "apps/flock-desktop"
PLUGIN = ROOT / "adapters/dsh-plugin-flock"
CARGO = ["cargo", "test", "--offline", "--locked", "--no-fail-fast"]
PNPM = shutil.which("pnpm") or "pnpm"
BUNDLED = ["--features", "bundled-adapters"]
DEFAULT = ("core", "store", "runtime", "upgrade", "worker", "default-lib", "default",
           "bundled-lib", "bundled", "dsh", "desktop", "demo")
EXTENDED = ("full-default", "full-bundled", "adapters")
# Keep the named targets explicit so removing a required test fails the run.
RELATED = """
federation_chaos_tests federation_message_consistency_tests
federation_polling_and_waiter_tests federation_room_sync_tests federation_tests
goal_dag_hardening_tests goal_loop_tests goal_tests hub_tests member_boundary_tests
reply_affinity_tests room_channels_hub_tests room_chat_tests room_context_dispatch_tests
room_coord_e2e_scenarios_tests room_coord_goal_fed_repro room_coord_goal_s10_tests
room_coord_handoff_e2e_tests room_coord_handoff_parser_tests room_coord_human_stop_tests
room_coord_inbox_race_repro room_coord_routing_repro room_coord_semantics_repro
room_dsh_ws_dispatch_tests room_joint_api room_joint_federation room_joint_goal
room_joint_inbox_api room_joint_inbox_identity room_joint_inbox_restart
room_joint_return room_joint_scheduling room_messaging_hardening_tests
room_request_lineage_http room_rounds_tests room_summary_api_tests
schedule_tests scheduler_stress_tests webhook_tests workspace_sync_tests
""".split()
LIB_FILTERS = ["queue::", "room", "inbox::", "handoff::", "goal", "state::", "ws::",
               "workspace_routing::", "dispatch_maps_foreign_workspace_by_git_remote",
               "plugins::process::", "webhook"]
UI_FILES = ["api.humanCoordination.test.ts", "HumanComposer.test.tsx",
            "RoomControlDialog.test.tsx", "roomChannels.test.tsx",
            "roomCoordData.test.ts", "roomCoordRepro.test.tsx",
            "roomSummary.test.tsx", "roomChannelsSummaryIntegration.test.tsx",
            "roomResilience.test.tsx", "roomGoalRequest.test.tsx", "flowGraph.test.ts"]
RESULT = re.compile(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored;")
SCENARIOS = json.loads(Path(__file__).with_name("room_scenarios.json").read_text(encoding="utf-8"))
CHECK_GROUPS = {"core", "store", "runtime", "default-lib", "default",
                "worker", "bundled", "vitest", "demo"}
if set(SCENARIOS) != {f"T{i:02}" for i in range(1, 23)} or any(
    not groups or set(groups) - CHECK_GROUPS or any(not cases for cases in groups.values())
    for groups in SCENARIOS.values()
):
    raise ValueError("incomplete room scenario matrix")


def check_scenarios(name, passed):
    # All default Hub cases must also pass with bundled adapters enabled.
    groups = {name, name.replace("bundled", "default")}
    result = {}
    for scenario, entries in SCENARIOS.items():
        required = {case for group in groups for case in entries.get(group, [])}
        if missing := sorted(required - passed):
            raise ValueError(f"{scenario} missing passing cases in {name}: {missing}")
        if required:
            result[scenario] = len(required)
    return result


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, encoding="utf-8").strip()


def check_demo(text, folder):
    trace = json.loads((folder / "trace.json").read_text(encoding="utf-8"))
    if not trace["desktop"] or any(
        f"T22{part}: 1 real Desktop component case passed" not in text for part in "ABC"
    ):
        raise ValueError("missing real Desktop component result")
    local = {e["event"]: e["data"] for e in trace["events"]}
    final = local["final_delivery"]
    messages = [e["data"] for e in trace["events"] if e["event"] == "ws_history"]
    by_id = {m["id"]: m for m in messages}
    original = by_id[final["request_id"]]
    review = local["review_ready"]
    result = by_id[trace["result"]]
    if (original["request_status"] != "pending_answer"
            or review["request_status"] != "pending_summary" or review["request_id"] != original["id"]
            or review["child"] != by_id[trace["review"]]["request_id"]
            or review["session"] != result["from_session"] or review["recipient"] != result["from_peer"]
            or result["request_status"] != "delivered" or result["root_request_status"] != "delivered"
            or not original["request_status_rev"] < review["revision"] < result["request_status_rev"]
            or local["partial_failure"]["request_status"] != "partial_success"
            or not any(m["request_id"] == local["stop"]["request_id"] and m["request_status"] == "stopped"
                       and m["request_stopped"] for m in messages)):
        raise ValueError("inconsistent request outcomes")
    answers = [m["id"] for m in messages if m["request_id"] == final["request_id"]
               and m["purpose"] in ("answer", "final")]
    starts = [e["data"] for e in trace["events"] if e["event"] == "start"]
    finishes = [e["data"]["delivery_id"] for e in trace["events"] if e["event"] == "finish"]
    if (answers != [trace["result"]] or local["summary"]["source_message_id"] != trace["review"]
            or len(starts) != sum(trace["starts"].values()) or len(set(finishes)) != len(starts)
            or sorted(s["delivery_id"] for s in starts) != sorted(finishes)
            or any(s["attempt"] != 1 or s["cwd"] != "project-" + s["room"] for s in starts)):
        raise ValueError("inconsistent message, session or execution records")
    if (trace["starts"] != {"Claude-R": 5, "Claude-S": 1, "C1": 0, "C2": 2, "pi": 0, "dsh": 0}
            or local["observers"]["claimed"] or final["count"] != 1
            or final["message_id"] != trace["result"] or final["source_message_id"] != trace["review"]
            or not local["reopen"]["paused"] or local["reopen"]["request_id"] != local["stop"]["request_id"]
            or {r["stop_status"] for r in local["stop"]["targets"]} != {"unconfirmed", "stopped"}
            or {r["status"] for r in local["partial_failure"]["deliveries"]} != {"delivered", "failed"}):
        raise ValueError("inconsistent local trace")
    fed = trace["federation"]
    events = {e["event"]: e for e in fed["events"]}
    statuses = {r["peer"]: r["status"] for r in events["partial"]["targets"]}
    stopped = {r["target_peer"]: r["stop_status"] for r in events["disconnected_stop"]["targets"]}
    if (fed["starts"] != {"worker:dsh/D2": 1, "worker:dsh/D3": 0, "dsh/D1": 1}
            or fed["cloud_claims"] != 2 or events["capabilities"]["wrong_deliveries"] != 0
            or events["reconnected"]["deliveries"] != 1 or events["progress"]["human_receipts"] != 0
            or events["inject_prompt"]["remote_delivery_id"] != events["submit"]["remote_delivery_id"]
            or events["reconnected"]["remote_delivery_id"] != events["submit"]["remote_delivery_id"]
            or events["final"]["turn_id"] != events["submit"]["delivery_id"]
            or events["final"]["count"] != 1 or events["final"]["status"] != "delivered"
            or events["progress"]["request_status"] != "pending_answer"
            or events["final"]["request_status"] != "delivered"
            or events["final"]["revision"] <= events["progress"]["revision"]
            or events["final"]["reply_to"] != events["submit"]["message_id"]
            or statuses != {"cloud-test": "delivered", "dsh": "failed", "worker:dsh": "remote_waiting"}
            or stopped.get("worker:dsh") != "unconfirmed"
            or events["disconnected_stop"]["request_id"] != events["partial"]["request_id"]):
        raise ValueError("inconsistent two-Hub trace")


def check_results(name, command, text, folder):
    if name == "worker-build":
        # Use the actual Cargo executable, including custom target directories.
        for line in text.splitlines():
            if not line.startswith('{"reason":"compiler-artifact"'):
                continue
            artifact = json.loads(line)
            if artifact["target"]["name"] == "flock-adapter-dsh" and artifact.get("executable"):
                return {"worker": str(Path(artifact["executable"]).resolve(strict=True))}
        raise ValueError("cargo did not emit a DSH worker")
    if name == "upgrade":
        for snapshot in ("master", "pr71", "pr72"):
            for attempt in (1, 2):
                if f"{snapshot} reopen {attempt}: OK" not in text:
                    raise ValueError(f"missing upgrade result for {snapshot} reopen {attempt}")
        return {"reopens": 6}
    if command[0] == "cargo":
        totals = []
        passed = set()
        selected = {command[i + 1] for i, arg in enumerate(command) if arg == "--test"}
        # Some targets spawn another copy of their test binary. Count the
        # final harness result once per Cargo target, never the nested one.
        for section in re.split(r"(?m)^[ \t]*Running (?=(?:tests[\\/]|unittests ))", text)[1:]:
            target = section.split(" (", 1)[0].replace("\\", "/")
            passed.update(f"{target}::{case}" for case in re.findall(r"^test (\S+) \.\.\. ok$", section, re.M))
            results = RESULT.findall(section)
            if not results:
                raise ValueError(f"missing test report for {target}")
            row = tuple(map(int, results[-1]))
            totals.append(row)
            if target.startswith("tests/") and row[0]:
                selected.discard(Path(target).stem)
        if not totals or not any(row[0] for row in totals):
            raise ValueError("no Rust tests passed")
        if selected:
            raise ValueError(f"missing test results or zero passed: {sorted(selected)}")
        if name == "demo":
            check_demo(text, folder)
        counts = dict(zip(("passed", "failed", "ignored"), map(sum, zip(*totals))))
        return {**counts, "targets": len(totals), "scenarios": check_scenarios(name, passed)}
    if name == "vitest":
        report = json.loads((folder / "vitest.json").read_text(encoding="utf-8"))
        suites = {Path(s["name"]).name: s["assertionResults"] for s in report["testResults"]}
        passed = set()
        for file in UI_FILES:
            cases = suites.get(file)
            if not cases or any(case["status"] != "passed" for case in cases):
                raise ValueError(f"missing, skipped or failing desktop tests in {file}")
            passed.update(f'{file}::{case["title"]}' for case in cases)
        return {"passed": report["numPassedTests"], "skipped": report["numPendingTests"],
                "failed": report["numFailedTests"], "files": len(report["testResults"]),
                "scenarios": check_scenarios(name, passed)}
    if name == "dsh-test":
        passed = re.search(r"\bpass\s+(\d+)", text)
        if not passed or not int(passed[1]):
            raise ValueError("missing DSH test results")
        return {"passed": int(passed[1])}
    return {}


def commands(group):
    if group == "upgrade":
        yield group, ROOT, [sys.executable, str(ROOT / "scripts/test_room_store_upgrades.py")]
    elif group == "worker":
        yield "worker-build", ROOT, ["cargo", "build", "--locked", "--offline", "-p",
                                     "flock-adapter-dsh", "--bin", "flock-adapter-dsh",
                                     "--message-format=json-render-diagnostics"]
        worker_cases = [case.split("::", 1)[1] for case in SCENARIOS["T11"]["worker"]]
        yield group, ROOT, [*CARGO, "-p", "flock-hub", "--test", "room_dsh_ws_dispatch_tests",
                            "--", "--ignored", "--exact", *worker_cases]
    elif group == "desktop":
        yield "tsc", DESKTOP, [PNPM, "exec", "tsc", "--noEmit", "--pretty", "false"]
        yield "vitest", DESKTOP, [PNPM, "exec", "vitest", "run", "--config", "vitest.config.ts",
                                  "--maxWorkers=4", "--minWorkers=1", "--testTimeout=60000"]
        yield "desktop-build", DESKTOP, [PNPM, "run", "build"]
    elif group == "dsh":
        for task in ("typecheck", "test", "build"):
            yield "dsh-" + task, PLUGIN, [PNPM, "run", task]
    else:
        args = ["-p", "flock-hub"]
        extra = ["--test-threads=2"]
        if "bundled" in group:
            args.extend(BUNDLED)
        if group in ("core", "store"):
            args = ["-p", f"flock-{group}", "--tests"]
        elif group == "runtime":
            args = ["-p", "flock-adapter-dsh", "--test", "runtime"]
        elif group == "adapters":
            args = ["-p", "flock-adapter-*", "--tests"]
        elif group == "demo":
            args.extend(["--test", "room_joint_demo"])
            extra.append("--nocapture")
        elif group.endswith("-lib"):
            args.append("--lib")
            extra.extend(LIB_FILTERS)
        elif group.startswith("full-"):
            args.append("--tests")
        else:
            targets = set(RELATED) | {p.stem for p in HUB.glob("room_*.rs")}
            targets.remove("room_joint_demo")
            if group == "default":
                targets.remove("room_coord_adapter_repro")
            for target in sorted(targets):
                args.extend(["--test", target])
        yield group, ROOT, [*CARGO, *args, "--", *extra]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--only", nargs="+", choices=DEFAULT + EXTENDED, default=DEFAULT)
    groups = parser.parse_args().only
    parent = ROOT / "target/rooms"
    parent.mkdir(parents=True, exist_ok=True)
    # Inherit the workspace ACL even if Windows uses a separate build account.
    folder = parent / ("r-" + uuid.uuid4().hex[:10])
    folder.mkdir()
    print(folder, flush=True)
    summary = {"commit": git("rev-parse", "HEAD"), "dirty": bool(git("status", "--porcelain")),
               "steps": []}
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_TERM_COLOR="never", NO_COLOR="1",
               TEMP=str(folder), TMP=str(folder), TMPDIR=str(folder))
    for key, value in {"CARGO_BUILD_JOBS": "4", "CARGO_INCREMENTAL": "0",
                       "CARGO_PROFILE_DEV_DEBUG": "0", "CARGO_PROFILE_TEST_DEBUG": "0"}.items():
        env.setdefault(key, value)
    for key in ["FLOCK_TEST_DESKTOP", "FLOCK_JOINT_DEMO_TRACE", "FORCE_COLOR"]:
        env.pop(key, None)
    for group in groups:
        for name, cwd, cmd in commands(group):
            print(f"Running {name}", flush=True)
            log = folder / f"{name}.log"
            local = env.copy()
            if name == "vitest":
                cmd.extend(["--reporter=default", "--reporter=json", f"--outputFile.json={folder / 'vitest.json'}"])
            if name == "demo":
                local.update(FLOCK_TEST_DESKTOP="1", FLOCK_JOINT_DEMO_TRACE=str(folder / "trace.json"))
            step = {"name": name, "cwd": cwd.relative_to(ROOT).as_posix(), "command": cmd}
            try:
                if name == "worker":
                    local.pop("FLOCK_ADAPTER_PREFIX", None)
                    local["FLOCK_TEST_DSH_WORKER"] = summary["steps"][-1]["worker"]
                with log.open("wb") as stream:
                    step["exit"] = subprocess.run(cmd, cwd=cwd, env=local, stdout=stream,
                                                   stderr=subprocess.STDOUT).returncode
                text = log.read_text(encoding="utf-8", errors="replace")
                step.update(check_results(name, cmd, text, folder))
            except (OSError, ValueError, KeyError) as error:
                step["error"] = str(error)
            summary["steps"].append(step)
            (folder / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
            print(name, {k: v for k, v in step.items() if k not in ("name", "command", "cwd")}, flush=True)
    summary["end_commit"] = git("rev-parse", "HEAD")
    summary["end_dirty"] = bool(git("status", "--porcelain"))
    (folder / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    if summary["commit"] != summary["end_commit"] or (not summary["dirty"] and summary["end_dirty"]):
        raise SystemExit("checkout changed during validation")
    if any(s.get("exit") != 0 or s.get("failed") or "error" in s for s in summary["steps"]):
        raise SystemExit(f"Review failed steps under {folder}")


if __name__ == "__main__":
    main()
