"""Command-line interface for the Tide repository intelligence index."""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from .index import query_file, query_symbols, update_index
from .session import session_start

DEFAULT_ROOT = Path(__file__).resolve().parents[2]


def _root(value: str | None) -> Path:
    return Path(value).resolve() if value else DEFAULT_ROOT


def _print_json(value: object) -> None:
    print(json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Tide incremental repository intelligence index")
    sub = parser.add_subparsers(dest="command", required=True)

    update = sub.add_parser("update", help="Incrementally update generated indexes")
    update.add_argument("--root", default=None)
    update.add_argument("--force", action="store_true", help="Re-hash all files and verify content identity")
    update.add_argument("--json", action="store_true", help="Print full stats JSON")

    query = sub.add_parser("query-symbol", help="Query indexed symbol locations")
    query.add_argument("name")
    query.add_argument("--root", default=None)
    query.add_argument("--exact", action="store_true")
    query.add_argument("--kind", default=None)
    query.add_argument("--limit", type=int, default=20)
    query.add_argument("--json", action="store_true")
    query.add_argument("--stats", action="store_true", help="Print retrieval byte stats to stderr")

    qfile = sub.add_parser("query-file", help="Show indexed metadata and symbols for one file")
    qfile.add_argument("path")
    qfile.add_argument("--root", default=None)

    session = sub.add_parser("session-start", help="Print compact project and checkpoint recovery view")
    session.add_argument("--root", default=None)
    session.add_argument("--stats", action="store_true", help="Print output byte count to stderr")

    args = parser.parse_args(argv)
    root = _root(args.root)

    if args.command == "update":
        stats = update_index(root, force=args.force)
        if args.json:
            _print_json(stats)
        else:
            print(
                "updated: files={files_total} new={files_new} changed={files_changed} "
                "removed={files_removed} mtime_reused={files_mtime_reused} "
                "content_reused={files_content_reused} rehashed={files_rehashed} "
                "bytes_hashed={bytes_hashed} source_bytes_reused_without_read={source_bytes_reused_without_read} "
                "symbols={symbols_total} dependencies={dependencies_total} "
                "evidence={evidence_records_total}".format(**stats)
            )
        return 0

    if args.command == "query-symbol":
        hits, output, stats = query_symbols(
            root, args.name, exact=args.exact, kind=args.kind, limit=args.limit,
        )
        if args.json:
            output = "".join(
                json.dumps(hit, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n"
                for hit in hits
            )
            output_bytes = len(output.encode("utf-8"))
            stats["output_bytes"] = output_bytes
            full = stats.get("full_file_bytes_if_read") or 0
            stats["byte_reduction_ratio"] = round(full / output_bytes, 2) if output_bytes and full else None
        sys.stdout.write(output)
        if args.stats:
            print(json.dumps(stats, ensure_ascii=False, sort_keys=True), file=sys.stderr)
        return 0 if stats.get("total_matches", 0) > 0 else 1

    if args.command == "query-file":
        record, output = query_file(root, args.path)
        if not record:
            print(f"not indexed: {args.path}", file=sys.stderr)
            return 1
        sys.stdout.write(output)
        return 0

    if args.command == "session-start":
        output = session_start(root)
        sys.stdout.write(output)
        if args.stats:
            print(json.dumps({"output_bytes": len(output.encode("utf-8")), "note": "measured bytes only"}), file=sys.stderr)
        return 0

    parser.error("unknown command")
    return 2
