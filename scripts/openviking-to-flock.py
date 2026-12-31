#!/usr/bin/env python3
"""Convert selected Markdown from OpenViking OVPack v3 into a Flock import bundle."""
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import zipfile

MAX_BUNDLE = 64 * 1024 * 1024
MAX_NOTE = 1024 * 1024
CATEGORIES = {"preferences": "user", "decisions": "project", "feedback": "feedback"}
HEX_DIGEST = re.compile(r"[0-9a-f]{64}")


def bounded_read(package, info, cap):
    if info.is_dir() or stat.S_ISLNK(info.external_attr >> 16) or info.file_size > cap:
        raise ValueError("Invalid or oversized archive member")
    with package.open(info) as member:
        data = member.read(cap + 1)
    if len(data) != info.file_size or len(data) > cap:
        raise ValueError("Unexpected archive member size")
    return data


def safe_parts(path):
    pieces = path.split("/")
    if any(p in {"", ".", ".."} or "\\" in p or any(ord(c) < 32 for c in p) for p in pieces):
        raise ValueError("Invalid archive path")
    return pieces


def to_ms(value):
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if value < 0:
            raise ValueError("Negative OpenViking timestamp")
        return int(value if value >= 10**11 else value * 1000)
    if isinstance(value, str) and value:
        dt = datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=datetime.timezone.utc)
        return int(dt.timestamp() * 1000)
    return None


def export(pack, prefix, project, agent, global_, limit):
    with zipfile.ZipFile(pack) as package:
        members = {}
        for item in package.infolist():
            if item.filename in members:
                raise ValueError("Duplicate archive member")
            members[item.filename] = item
        manifests = [name for name in members if re.fullmatch(r"[^/]+/_ovpack/manifest.json", name)]
        if len(manifests) != 1:
            raise ValueError("Expected one OVPack manifest")
        manifest_name = manifests[0]
        manifest = json.loads(bounded_read(package, members[manifest_name], MAX_BUNDLE))
        if manifest.get("kind") != "openviking.ovpack" or manifest.get("format_version") != 3:
            raise ValueError("Expected OpenViking OVPack v3")
        base = manifest_name.split("/")[0]
        root = manifest["root"]["uri"]
        if not root.startswith("viking://"):
            raise ValueError("Invalid OpenViking root URI")
        safe_parts(base)
        if root != "viking://":
            safe_parts(root[9:])
        safe_parts(prefix.rstrip("/")[9:])
        files = sorted((entry for entry in manifest["entries"] if entry["kind"] == "file"),
                       key=lambda entry: entry["path"])
        content = [{k: item[k] for k in ("path", "size", "sha256")} for item in files]
        encoded = json.dumps(content, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()
        if hashlib.sha256(encoded).hexdigest() != manifest["content_sha256"]:
            raise ValueError("Invalid OVPack content checksum")
        info = manifest["index"]["records"]
        if info["path"] != "_ovpack/index_records.jsonl":
            raise ValueError("Invalid OVPack index path")
        index = bounded_read(package, members[f"{base}/{info['path']}"], MAX_BUNDLE)
        if hashlib.sha256(index).hexdigest() != info["sha256"] or len(index.splitlines()) != info["count"]:
            raise ValueError("Invalid OVPack index checksum or record count")
        dates = {}
        # One record per level. Standard v3 portable scalars omit dates. Some
        # producers include them on the file's level-2 record.
        for line in index.splitlines():
            record = json.loads(line)
            if record.get("kind") != "file" or record.get("level") != 2:
                continue
            fields = record.get("scalars", {})
            created = to_ms(fields.get("created_at", record.get("created_at")))
            updated = to_ms(fields.get("updated_at", record.get("updated_at")))
            if created is not None and updated is not None and created > updated:
                raise ValueError("Inconsistent OpenViking timestamps")
            dates[record["path"]] = (created or 0, updated or created or 0)
        visited, records = set(), []
        size = 0
        skipped = 0
        for entry in files:
            rel = entry["path"]
            parts = safe_parts(rel)
            if rel in visited:
                raise ValueError("Duplicate manifest entry")
            visited.add(rel)
            uri = root + ("" if root == "viking://" else "/") + rel
            if not uri.startswith(prefix.rstrip("/") + "/") or "/memories/" not in uri:
                continue
            if any(part.startswith(".") for part in parts) or not rel.endswith(".md"):
                skipped += 1
                continue
            if uri.startswith("viking://agent/") and not agent:
                raise ValueError("Map agent memories to an explicit --agent partition")
            if len(records) == limit:
                raise ValueError("Selection exceeded --limit. Narrow --prefix or raise the limit.")
            item = members[f"{base}/files/{rel}"]
            body = bounded_read(package, item, MAX_NOTE)
            expected = entry.get("sha256", "")
            if (len(body) != entry["size"] or not HEX_DIGEST.fullmatch(expected)
                    or hashlib.sha256(body).hexdigest() != expected):
                raise ValueError("Archive content failed checksum verification")
            size += len(body)
            if size > MAX_BUNDLE // 2:
                raise ValueError("Selected content is too large for one bundle")
            after = uri.split("/memories/", 1)[1].split("/")
            kind = CATEGORIES.get(after[0], "reference") if len(after) > 1 else "reference"
            # Older exports may omit index timestamps. Zero explicitly means unknown.
            created, updated = dates.get(rel, (0, 0))
            note = {"uri": uri, "title": parts[-1][:-3], "kind": kind, "content": body.decode("utf-8"),
                    "created_at_ms": created, "updated_at_ms": updated}
            if project:
                note["project_path"] = project
            elif agent:
                note["agent"] = agent
            elif not global_:
                raise ValueError("Select a destination scope explicitly")
            records.append(note)
        if not records:
            raise ValueError("No Markdown memories selected")
        return records, skipped


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pack", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--prefix", required=True, help="Exact source subtree URI")
    dest = parser.add_mutually_exclusive_group(required=True)
    dest.add_argument("--project", help="Absolute workspace path")
    dest.add_argument("--agent")
    dest.add_argument("--global", action="store_true", dest="global_")
    parser.add_argument("--limit", type=int, default=200)
    args = parser.parse_args()
    if not 0 < args.limit <= 20000 or not args.prefix.startswith("viking://"):
        parser.error("invalid --limit or --prefix")
    try:
        records, skipped = export(args.pack, args.prefix, args.project, args.agent, args.global_, args.limit)
        data = json.dumps({"version": 1, "notes": records}, ensure_ascii=False).encode()
        if len(data) > MAX_BUNDLE:
            raise ValueError("Encoded bundle exceeds 64 MiB")
        # Exclusive create and private by default. Never overwrite a reviewed bundle.
        with os.fdopen(os.open(args.output, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as output:
            output.write(data)
        print(json.dumps({"exported": len(records), "skipped_non_notes": skipped,
                          "unknown_timestamps": sum(n["updated_at_ms"] == 0 for n in records)}))
    except (ValueError, TypeError, AttributeError, OverflowError, KeyError, OSError, zipfile.BadZipFile) as exc:
        parser.exit(1, f"OpenViking export failed: {exc}\n")


if __name__ == "__main__":
    main()
