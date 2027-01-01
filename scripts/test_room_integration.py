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
schedule_tests webhook_tests
""".split()
LIB_FILTERS = ["queue::", "room", "inbox::", "handoff::", "goal", "state::", "ws::",
               "workspace_routing::", "dispatch_maps_foreign_workspace_by_git_remote",
               "plugins::process::", "webhook"]
UI_FILES = ["api.humanCoordination.test.ts", "HumanComposer.test.tsx",
            "RoomControlDialog.test.tsx", "roomChannels.test.tsx",
            "roomCoordData.test.ts", "roomCoordRepro.test.tsx",
            "roomSummary.test.tsx", "roomChannelsSummaryIntegration.test.tsx"]
UI_CASES = [
    "T14 preserves per-channel reply, session, model, attachment and newer input through a late ACK",
    "T15 locates an old source by ID beyond 501 unrelated main messages and scopes the search to its channel",
    "T13 distinguishes an attributed supplement from a new quote and reports each stop result",
    "T19 includes the chosen originating request only on the room Goal submission",
    "only invokes the bound native session after an explicit message action",
    "shows a conflict toast on save (409) and preserves the draft",
]
RESULT = re.compile(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored;")
REQUIRED = {
    "core": ["room_context::tests::only_the_resolved_recipient_loads_context"],
    "store": ["independent_sqlite_connections_converge_under_concurrent_ab_ba_creation",
              "t01_unknown_history_never_gains_ownership_or_runs_an_automatic_handoff",
              "t10_concurrent_explicit_and_native_replies_have_one_result_and_one_receipt",
              "t16_cross_channel_tool_and_body_share_a_turn_but_independent_quotes_do_not",
              "t17_opposite_live_transfers_share_one_round_but_not_another_topic_or_request",
              "t18_concurrent_retry_and_proposal_check_source_and_persist_clear_authority",
              "legacy_rooms_migrate_idempotently_and_keep_the_revision_after_reopening",
              "inferred_checkout_cannot_replace_a_concurrent_user_or_worktree_binding"],
    "runtime": ["runtime_create_session_inject_prompt_and_echo_safe_turn_completed"],
    "worker": ["test_dsh_plugin_create_session_rejects_streaming_session_in_another_room"],
    "default-lib": ["t02_confirmed_route_changed_while_waiting_to_publish_is_rejected",
                    "auto_reserves_sessions_for_active_rooms_and_existing_warns",
                    "t11_room_usage_and_purpose_changes_do_not_repeat_the_creation_webhook",
                    "dispatch_maps_foreign_workspace_by_git_remote"],
    "default": ["t02_confirm_scoped_targets_revalidate_members_and_replay_once",
                "rc03_only_s2_claims_in_either_listener_order",
                "t03_ack_requires_the_readers_store_session_channel_and_attempt",
                "t03_tail_or_foreign_waiter_does_not_block_older_push",
                "cross_room_reply_dispatches_to_the_sender_without_a_new_session",
                "only_one_room_reader_can_absorb_the_reply_and_push_cannot_replay_it",
                "t04_same_millisecond_requests_keep_deadlines_models_workspaces_and_parents",
                "member_removed_before_final_gate_check_leaves_no_channel_message_or_delivery",
                "concurrent_first_sends_use_publication_order_for_channel_cursor_and_hops",
                "t05_no_new_permission_does_not_authorize_an_unrelated_adapter_fallback",
                "t05_unresolved_auto_pull_and_room_ack_require_the_intended_project",
                "t05_wrong_peer_reader_neither_blocks_resolution_nor_steals_a_live_offer",
                "t05_confirmed_project_is_pinned_across_queue_delay_or_disappearance",
                "t06_second_insert_rolls_back_everything_and_same_confirmed_operation_can_retry",
                "t07_201_unread_in_order_across_restarts_without_replaying_taken_items",
                "t07_room_wait_from_tail_does_not_starve_older_pull",
                "t08_pull_keeps_bound_session_across_both_pause_orders_and_reboot",
                "t08_same_timestamp_resume_releases_old_pull_and_dropped_reader_wakes_new_pull",
                "t09_pause_cancel_and_stop_between_reservation_and_runtime_receipt",
                "t09_room_ack_cannot_reclaim_started_or_uncertain_push",
                "t10_ws_promotes_or_reclassifies_the_original_row_and_refreshes_late_usage_once",
                "t12_rest_and_mcp_distinguish_receipts_from_history_beyond_1000_deliveries",
                "t13_realtime_history_supplement_stop_and_independent_quote",
                "t15_channel_search_source_jump_and_tied_history_pages_after_main_flood",
                "t16_body_then_late_tool_same_turn_starts_beta_once",
                "t17_two_http_senders_converge_on_one_channel_round_and_verified_summary_source",
                "t17_review_return_mixed_resumes_a_new_turn_for_later_mentions",
                "t17_review_return_does_not_restart_already_finished_coordinator",
                "t17_review_return_mixed_reopens_without_replaying_or_sharing_late_attachments",
                "t17_review_return_for_explicit_request_with_automatic_mentions_off",
                "t17_review_return_mixed_and_standalone_cannot_both_be_confirmed",
                "t18_http_mcp_omitted_round_fields_cannot_bypass_the_coordinator_or_revive_a_clear",
                "t19_request_goal_replay_partial_retry_review_and_result_survive_reopen",
                "t20_t21_paired_hubs_reconnect_and_replay_once",
                "t21_human_preview_and_send_refuse_unsupported_subchannel_transport"],
    "demo": ["t22_desktop_to_hub_review_restart_and_remote_delivery"],
}
REQUIRED["bundled-lib"] = REQUIRED["default-lib"]
REQUIRED["bundled"] = REQUIRED["default"] + [
    "rc04_new_cli_session_routes_before_exit_without_ui",
    "antigravity_stop_fallback_wakes_muse_poller_and_dedupes_flock_send",
    "t11_explicit_reply_and_repeated_dsh_completion_publish_once",
    "t11_dsh_opposite_completion_order_keeps_channels_usage_and_notifications_separate",
    "test_dsh_bundled_create_session_rejects_another_rooms_session",
]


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
        selected = {command[i + 1] for i, arg in enumerate(command) if arg == "--test"}
        # Some targets spawn another copy of their test binary. Count the
        # final harness result once per Cargo target, never the nested one.
        for section in re.split(r"(?m)^[ \t]*Running (?=(?:tests[\\/]|unittests ))", text)[1:]:
            target = section.split(" (", 1)[0].replace("\\", "/")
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
        for case in REQUIRED.get(name, []):
            if not re.search(r"(?m)^test (?:[\w:]+::)?" + re.escape(case) + r" \.\.\. ok$", text):
                raise ValueError(f"missing passing test {case}")
        if name == "demo":
            check_demo(text, folder)
        counts = dict(zip(("passed", "failed", "ignored"), map(sum, zip(*totals))))
        return {**counts, "targets": len(totals)}
    if name == "vitest":
        report = json.loads((folder / "vitest.json").read_text(encoding="utf-8"))
        suites = {Path(s["name"]).name: s["assertionResults"] for s in report["testResults"]}
        passed = set()
        for file in UI_FILES:
            cases = suites.get(file)
            if not cases or any(case["status"] != "passed" for case in cases):
                raise ValueError(f"missing, skipped or failing desktop tests in {file}")
            passed.update(case["title"] for case in cases)
        missing = set(UI_CASES) - passed
        if missing:
            raise ValueError(f"missing desktop cases: {sorted(missing)}")
        return {"passed": report["numPassedTests"], "skipped": report["numPendingTests"],
                "failed": report["numFailedTests"], "files": len(report["testResults"])}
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
        yield group, ROOT, [*CARGO, "-p", "flock-hub", "--test", "room_dsh_ws_dispatch_tests",
                            "--", "--ignored", "--exact", *REQUIRED[group]]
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
