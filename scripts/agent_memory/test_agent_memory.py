"""Deterministic tests for the Tide incremental repository intelligence index."""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))

from agent_memory.index import load_jsonl, query_symbols, update_index  # noqa: E402
from agent_memory.session import session_start  # noqa: E402

LAUNCHER = SCRIPTS / "agent-memory.py"


def write_file(root: Path, rel: str, text: str) -> Path:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")
    return path


class AgentMemoryIndexTests(unittest.TestCase):
    def setUp(self) -> None:
        temp_root = ROOT / ".tmp"
        temp_root.mkdir(exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(prefix="agent-memory-test-", dir=str(temp_root))
        self.root = Path(self.temp.name)
        write_file(self.root, ".agent-memory/PROJECT.md", "# Fixture project\nFixture purpose.")
        write_file(self.root, "PROJECT.md", "# Fixture repo\n")
        write_file(self.root, "desktop/Cargo.toml", '[workspace]\nmembers = ["src/a", "src/b"]\n')
        write_file(
            self.root, "desktop/src/a/Cargo.toml",
            '[package]\nname = "alpha"\n[dependencies]\nbeta = { path = "../b" }\n',
        )
        write_file(self.root, "desktop/src/b/Cargo.toml", '[package]\nname = "beta"\n')
        write_file(
            self.root, "desktop/src/a/src/lib.rs",
            "//! Alpha fixture module.\npub fn alpha() -> i32 {\n    1\n}\n\n"
            "#[test]\nfn alpha_works() {\n    assert_eq!(alpha(), 1);\n}\n",
        )
        write_file(
            self.root, "desktop/src/b/src/lib.rs",
            "pub struct Beta {\n    pub x: u8,\n}\nimpl Beta {\n"
            "    pub fn beta_method(&self) -> u8 { self.x }\n}\n",
        )
        write_file(self.root, "feed/wire.py", "def encode():\n    return 'ok'\n")
        write_file(
            self.root, "feed/capture.py",
            '"""Feed fixture."""\nfrom wire import encode\n\ndef capture():\n    return encode()\n',
        )
        write_file(self.root, "docs/guide.md", "# Guide\nIntro\n## Section\nText\n")
        write_file(
            self.root, "reports/master/EXECUTION_STATE.json",
            json.dumps({
                "mission": "TEST", "updated": "2026-12-20",
                "tasks": [
                    {"id": "T1", "status": "VERIFIED"},
                    {"id": "T2", "status": "ACTIVE", "next": "do next"},
                ],
                "next_actionable": "Do the next thing",
            }),
        )
        write_file(
            self.root, "reports/master/evidence/sample-core-types-0123456789abcdef0123456789abcdef.txt",
            "cargo test --locked --offline -p core-types\n"
            "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"
            "exit code 0\n",
        )
        write_file(self.root, "reports/history-export.jsonl", '{"text":"SECRET_HISTORY_SENTINEL"}\n')
        for rel in (
            "desktop/target/ignored.rs", ".git/config", "feed/credentials.txt",
            "feed/secrets.json", "feed/.env", "node_modules/x.js",
        ):
            write_file(self.root, rel, "IGNORED_SENTINEL\n")

    def tearDown(self) -> None:
        self.temp.cleanup()

    def test_incremental_reuse_invalidation_query_and_recovery(self) -> None:
        first = update_index(self.root)
        self.assertGreaterEqual(first["files_new"], 10)
        files_path = self.root / ".agent-memory/FILES.jsonl"
        symbols_path = self.root / ".agent-memory/SYMBOLS.jsonl"
        files = {record["path"]: record for record in load_jsonl(files_path)}
        symbols = load_jsonl(symbols_path)
        names = {record["symbol"] for record in symbols}
        expected = {
            "desktop/src/a/src/lib.rs", "desktop/src/b/src/lib.rs", "feed/capture.py",
            "feed/wire.py", "docs/guide.md",
        }
        self.assertTrue(expected.issubset(files))
        for forbidden in (
            "desktop/target/ignored.rs", ".git/config", "feed/credentials.txt",
            "feed/secrets.json", "feed/.env", "node_modules/x.js",
        ):
            self.assertNotIn(forbidden, files)
        self.assertTrue({"alpha", "alpha_works", "Beta", "beta_method", "capture", "encode"}.issubset(names))
        alpha_work = next(item for item in symbols if item["symbol"] == "alpha_works")
        self.assertEqual(alpha_work["kind"], "test")
        self.assertEqual(alpha_work["parent"], None)
        beta_method = next(item for item in symbols if item["symbol"] == "beta_method")
        self.assertEqual(beta_method["parent"], "impl Beta")
        guide_symbols = [item["symbol"] for item in symbols if item["path"] == "docs/guide.md"]
        self.assertEqual(guide_symbols, ["Guide", "Section"])

        deps = load_jsonl(self.root / ".agent-memory/DEPENDENCIES.jsonl")
        self.assertTrue(any(
            item["from"] == "alpha" and item["to"] == "beta"
            and item["kind"] == "cargo_dependencies" and item["verified"] is True
            for item in deps
        ))
        self.assertTrue(any(
            item["source"] == "feed/capture.py" and item["to"] == "feed/wire.py"
            and item["kind"] == "python_local_import" and item["verified"] is True
            for item in deps
        ))
        evidence = load_jsonl(self.root / ".agent-memory/EVIDENCE_INDEX.jsonl")
        sample = next(item for item in evidence if "sample-core-types" in item["path"])
        self.assertEqual(sample["tests_passed"], 3)
        self.assertEqual(sample["tests_failed"], 0)
        self.assertEqual(sample["exit_code"], 0)
        self.assertEqual(sample["log_status"], "PASS")
        self.assertIn("cargo test", sample["command"])
        self.assertEqual(sample["component"], "core-types")

        symbols_before = symbols_path.read_bytes()
        second = update_index(self.root)
        self.assertEqual(second["files_rehashed"], 0)
        self.assertEqual(second["bytes_hashed"], 0)
        self.assertEqual(second["files_mtime_reused"], first["files_total"])
        self.assertEqual(second["files_new"], 0)
        self.assertEqual(second["files_changed"], 0)
        self.assertEqual(symbols_path.read_bytes(), symbols_before)

        # Force verification re-hashes all files but reuses parsed records when content is identical.
        forced = update_index(self.root, force=True)
        self.assertEqual(forced["files_rehashed"], first["files_total"])
        self.assertEqual(forced["files_content_reused"], first["files_total"])
        self.assertEqual(symbols_path.read_bytes(), symbols_before)

        b_path = self.root / "desktop/src/b/src/lib.rs"
        old_b_record = files["desktop/src/b/src/lib.rs"]
        old_b_symbols = [item for item in symbols if item["path"] == "desktop/src/b/src/lib.rs"]
        a_path = self.root / "desktop/src/a/src/lib.rs"
        old_stat = a_path.stat()
        write_file(
            self.root, "desktop/src/a/src/lib.rs",
            "//! Gamma fixture module.\npub fn gamma() -> i32 {\n    2\n}\n\n"
            "#[test]\nfn gamma_works() {\n    assert_eq!(gamma(), 2);\n}\n",
        )
        os.utime(a_path, ns=(old_stat.st_atime_ns, old_stat.st_mtime_ns + 1_500_000_000))

        changed = update_index(self.root)
        self.assertEqual(changed["files_changed"], 1)
        self.assertEqual(changed["files_rehashed"], 1)
        self.assertEqual(changed["files_new"], 0)
        self.assertEqual(changed["files_mtime_reused"], first["files_total"] - 1)
        files_after = {record["path"]: record for record in load_jsonl(files_path)}
        self.assertEqual(files_after["desktop/src/b/src/lib.rs"], old_b_record)
        new_symbols = load_jsonl(symbols_path)
        a_names = {item["symbol"] for item in new_symbols if item["path"] == "desktop/src/a/src/lib.rs"}
        self.assertIn("gamma", a_names)
        self.assertNotIn("alpha", a_names)
        self.assertEqual(
            [item for item in new_symbols if item["path"] == "desktop/src/b/src/lib.rs"],
            old_b_symbols,
        )
        hits, text, stats = query_symbols(self.root, "gamma")
        self.assertEqual(len(hits), 2)
        exact_hits, _, _ = query_symbols(self.root, "gamma", exact=True)
        self.assertEqual(len(exact_hits), 1)
        self.assertIn("desktop/src/a/src/lib.rs", text)
        self.assertGreater(stats["full_file_bytes_if_read"], 0)
        self.assertGreater(stats["output_bytes"], 0)
        self.assertIsNotNone(stats["byte_reduction_ratio"])
        self.assertEqual(query_symbols(self.root, "alpha")[0], [])

        # Unchanged content with a new mtime is detected by hash and keeps parsed symbols.
        b_stat = b_path.stat()
        os.utime(b_path, ns=(b_stat.st_atime_ns, b_stat.st_mtime_ns + 1_000_000_000))
        touched = update_index(self.root)
        self.assertEqual(touched["files_rehashed"], 1)
        self.assertEqual(touched["files_content_reused"], 1)
        self.assertEqual(touched["files_touched_same_content"], 1)
        self.assertEqual(touched["files_changed"], 0)

        b_path.unlink()
        removed = update_index(self.root)
        self.assertEqual(removed["files_removed"], 1)
        final_files = {record["path"] for record in load_jsonl(files_path)}
        self.assertNotIn("desktop/src/b/src/lib.rs", final_files)
        final_symbols = {item["symbol"] for item in load_jsonl(symbols_path)}
        self.assertNotIn("beta_method", final_symbols)
        self.assertEqual(query_symbols(self.root, "beta_method")[0], [])

        proc = subprocess.run(
            [sys.executable, str(LAUNCHER), "query-symbol", "gamma", "--root", str(self.root), "--stats"],
            capture_output=True, text=True, encoding="utf-8", timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("desktop/src/a/src/lib.rs", proc.stdout)
        self.assertIn("gamma", proc.stdout)
        cli_stats = json.loads(proc.stderr.strip().splitlines()[-1])
        self.assertGreater(cli_stats["output_bytes"], 0)
        self.assertGreater(cli_stats["full_file_bytes_if_read"], 0)
        self.assertIsNotNone(cli_stats["byte_reduction_ratio"])

        recovery = session_start(self.root)
        self.assertNotIn("SECRET_HISTORY_SENTINEL", recovery)
        self.assertNotIn("IGNORED_SENTINEL", recovery)
        self.assertIn("Fixture purpose.", recovery)
        self.assertIn("Do the next thing", recovery)
        self.assertIn("T2: ACTIVE", recovery)
        self.assertLess(len(recovery.encode("utf-8")), 20000)


if __name__ == "__main__":
    unittest.main(verbosity=2)
