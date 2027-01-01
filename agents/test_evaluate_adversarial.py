"""QH-10H adversarial contract tests for the pure-logic surfaces of agents/evaluate.py.

Every expectation is derived by hand from the source in agents/evaluate.py and
standard math. The only reference transcription is the whole-session bootstrap
algorithm, which is explicitly a determinism/parity check.

Run from the worktree root:
    python -B -m unittest discover -s agents -p test_evaluate_adversarial.py -v
"""
import datetime as dt
import hashlib
import io
import random
import shutil
import tempfile
import unittest
from pathlib import Path

import evaluate as evaluate_module
from evaluate import (
    BOOTSTRAP_RESAMPLES,
    BOOTSTRAP_SEED,
    CAPITAL,
    MAX_OUTPUT_BYTES,
    MAX_OUTPUT_LINE,
    MAX_SESSION_BYTES,
    MAX_SESSIONS,
    SESSION_TIMEOUT_SECONDS,
    aggregate,
    bounded_file_sha256,
    evaluate,
    file_sha256,
    manifest,
    prebuilt_agent,
    require,
    run_session,
    whole_session_bootstrap,
)

HEADER = b'now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty'
DATA = b',1,2,3,4,5\n'


def session(first, header=HEADER, newline=b'\n'):
    """Valid session bytes: header line followed by one data row starting with first."""
    return header + newline + str(first).encode('ascii') + DATA


def bootstrap_reference(values, seed):
    """Independent transcription of evaluate.py:137-147 (parity check only)."""
    rng = random.Random(seed)
    count = len(values)
    totals = sorted(
        sum(values[rng.randrange(count)] for _ in range(count))
        for _ in range(10000)
    )
    lower, upper = totals[250], totals[9749]
    return dict(
        seed=seed,
        resamples=10000,
        session_count=count,
        interval_p=[lower, upper],
        mean_daily_net_interval_p=[lower / count, upper / count],
    )


def day_row(net_p, closed=1, wins=0, locked=False, flat=True):
    return dict(flat=flat, closed=closed, wins=wins, net_p=net_p, locked=locked)


class TestEvaluateAdversarial(unittest.TestCase):
    def tmpdir(self):
        path = Path(tempfile.mkdtemp(prefix='qh10h-'))
        self.addCleanup(shutil.rmtree, path, ignore_errors=True)
        return path

    def assert_no_prebuilt_executable(self):
        # Worktree carries no built lab binary; guard the prebuilt_agent assumption
        # explicitly so a later build fails loudly instead of silently weakening.
        for candidate in (
            evaluate_module.LAB / 'target' / 'x86_64-pc-windows-gnu' / 'debug' / 'agents.exe',
            evaluate_module.LAB / 'target' / 'debug' / 'agents.exe',
        ):
            self.assertFalse(candidate.exists())

    # ---------------------------------------------------------------- require
    def test_require_contract(self):
        self.assertIsNone(require(True, 'unused'))
        self.assertIsNone(require(1, 'unused'))
        self.assertIsNone(require('ok', 'unused'))
        self.assertIsNone(require([0], 'unused'))
        for falsy in (False, 0, 0.0, '', [], {}, None):
            with self.assertRaises(ValueError) as ctx:
                require(falsy, 'exact message')
            self.assertEqual(str(ctx.exception), 'exact message')

    # -------------------------------------------------------------- constants
    def test_constant_contract(self):
        self.assertEqual(CAPITAL, 5_000_000)
        self.assertEqual(MAX_SESSIONS, 512)
        self.assertEqual(BOOTSTRAP_RESAMPLES, 10_000)
        self.assertEqual(BOOTSTRAP_SEED, 20261219)
        self.assertEqual(MAX_SESSION_BYTES, 32 * 1024 * 1024)
        self.assertEqual(MAX_OUTPUT_LINE, 16 * 1024)
        self.assertEqual(MAX_OUTPUT_BYTES, 64 * 1024 * 1024)
        self.assertEqual(SESSION_TIMEOUT_SECONDS, 60)

    # --------------------------------------------------------------- manifest
    def test_manifest_valid_sessions_sorted_with_days_and_digests(self):
        folder = self.tmpdir()
        # Hand-derived days: (first + 19_800_000) // 86_400_000
        #   0            -> 19_800_000 // 86_400_000 = 0 -> 1970-01-01
        #   66_600_000   -> 86_400_000 // 86_400_000 = 1 -> 1970-01-02
        #   153_000_000  -> 172_800_000 // 86_400_000 = 2 -> 1970-01-03
        payloads = {
            '01.csv': session(0),
            '02.csv': session(66_600_000),
            '10.csv': session(153_000_000),
        }
        for name, data in payloads.items():
            (folder / name).write_bytes(data)
        expected = [
            (folder / '01.csv', dt.date(1970, 1, 1),
             hashlib.sha256(payloads['01.csv']).hexdigest()),
            (folder / '02.csv', dt.date(1970, 1, 2),
             hashlib.sha256(payloads['02.csv']).hexdigest()),
            (folder / '10.csv', dt.date(1970, 1, 3),
             hashlib.sha256(payloads['10.csv']).hexdigest()),
        ]
        result = manifest(folder)
        self.assertEqual(result, expected)
        for path, _day, digest in result:
            self.assertEqual(digest, file_sha256(path))
            self.assertEqual(len(digest), 64)

    def test_manifest_day_boundaries_and_negative_first_floors(self):
        cases = [
            (66_599_999, dt.date(1970, 1, 1)),    # total 86_399_999: remainder 86_399_999
            (66_600_000, dt.date(1970, 1, 2)),    # total 86_400_000: remainder 0
            (152_999_999, dt.date(1970, 1, 2)),   # total 172_799_999: just below 2 days
            (153_000_000, dt.date(1970, 1, 3)),   # total 172_800_000: exactly 2 days
            (239_400_000, dt.date(1970, 1, 4)),   # total 259_200_000: exactly 3 days
            (-1, dt.date(1970, 1, 1)),            # total 19_799_999 -> day 0
            (-19_800_000, dt.date(1970, 1, 1)),   # total 0 -> day 0
            (-19_800_001, dt.date(1969, 12, 31)), # total -1 floor-divides to -1 day
        ]
        for first, expected_day in cases:
            with self.subTest(first=first):
                folder = self.tmpdir()
                (folder / 'a.csv').write_bytes(session(first))
                result = manifest(folder)
                self.assertEqual(len(result), 1)
                self.assertEqual(result[0][1], expected_day)

    def test_manifest_sort_is_lexicographic_in_filename_order(self):
        # files.sort() (evaluate.py:31) is lexicographic: '10.csv' < '2.csv'.
        # Numeric ordering would place 2.csv first and reject the pair as decreasing.
        folder = self.tmpdir()
        (folder / '10.csv').write_bytes(session(153_000_000))  # 1970-01-03
        (folder / '2.csv').write_bytes(session(239_400_000))   # 1970-01-04
        result = manifest(folder)
        self.assertEqual([p.name for p, _, _ in result], ['10.csv', '2.csv'])
        self.assertEqual([day for _, day, _ in result],
                         [dt.date(1970, 1, 3), dt.date(1970, 1, 4)])

    def test_manifest_requires_strictly_increasing_dates(self):
        message = 'session dates must increase in filename order'
        # Equal day derived from different first values (both total into day 0).
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(session(0))
        (folder / 'b.csv').write_bytes(session(66_599_999))
        with self.assertRaisesRegex(ValueError, message):
            manifest(folder)
        # Identical dates in different files.
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(session(66_600_000))
        (folder / 'b.csv').write_bytes(session(66_600_000))
        with self.assertRaisesRegex(ValueError, message):
            manifest(folder)
        # Decreasing dates in filename order.
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(session(153_000_000))
        (folder / 'b.csv').write_bytes(session(66_600_000))
        with self.assertRaisesRegex(ValueError, message):
            manifest(folder)
        # Reversing the same two payloads across the filenames is accepted.
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(session(66_600_000))
        (folder / 'b.csv').write_bytes(session(153_000_000))
        self.assertEqual([p.name for p, _, _ in manifest(folder)], ['a.csv', 'b.csv'])

    def test_manifest_header_schema_tolerance_and_limits(self):
        # readline(257).rstrip() (evaluate.py:39) strips CR/LF and trailing spaces.
        accepted = [
            HEADER + b'\r\n' + b'66600000' + DATA,
            HEADER + b'   \r\n' + b'66600000' + DATA,
            HEADER + b'\n' + b'66600000' + DATA.rstrip(b'\n'),
        ]
        for payload in accepted:
            with self.subTest(payload=payload[:60]):
                folder = self.tmpdir()
                (folder / 'a.csv').write_bytes(payload)
                self.assertEqual(manifest(folder)[0][1], dt.date(1970, 1, 2))
        rejected = [
            b'now_ms,source_ms,bid_p,ask_p,bid_qty\n66600000,1,2,3,4,5\n',   # missing column
            b' ' + HEADER + b'\n66600000,1,2,3,4,5\n',                       # leading space
            b'\xef\xbb\xbf' + HEADER + b'\n66600000,1,2,3,4,5\n',            # UTF-8 BOM kept
            b'now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty,X' * 6 + b'\n66600000,1,2,3,4,5\n',
        ]
        for payload in rejected:
            with self.subTest(payload=payload[:60]):
                folder = self.tmpdir()
                (folder / 'a.csv').write_bytes(payload)
                with self.assertRaisesRegex(ValueError, 'wrong CSV schema'):
                    manifest(folder)
        # Sharp edge (evaluate.py:39-40): a header padded with spaces past the 256-byte
        # readline cap passes the schema check because rstrip() strips the padding, and
        # the leftover padding bytes are then read as the "first data row", so int()
        # raises instead of the schema check.
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(HEADER + b' ' * 300 + b'\n66600000' + DATA)
        with self.assertRaisesRegex(ValueError, 'invalid literal for int'):
            manifest(folder)

    def test_manifest_rejects_malformed_data_rows(self):
        bad_payloads = [
            HEADER + b'\n',                       # header only: empty first readline
            HEADER + b'\n\n',                     # blank data line
            HEADER + b'\nabc,1,2,3,4,5\n',        # non-integer first field
            HEADER + b'\n   ,1,2,3,4,5\n',        # whitespace-only first field
            HEADER + b'\n66600000.5,1,2,3,4,5\n', # float first field
        ]
        for payload in bad_payloads:
            with self.subTest(payload=payload):
                folder = self.tmpdir()
                (folder / 'a.csv').write_bytes(payload)
                with self.assertRaisesRegex(ValueError, 'invalid literal for int'):
                    manifest(folder)
        # int() accepts surrounding whitespace, so an indented integer still parses.
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(HEADER + b'\n  66600000,1\n')
        self.assertEqual(manifest(folder)[0][1], dt.date(1970, 1, 2))

    def test_manifest_rejects_empty_missing_and_non_session_folders(self):
        # Empty directory.
        folder = self.tmpdir()
        with self.assertRaisesRegex(ValueError, 'need at least one CSV session per folder'):
            manifest(folder)
        # Nonexistent directory: Path.glob yields nothing rather than raising OSError.
        with self.assertRaisesRegex(ValueError, 'need at least one CSV session per folder'):
            manifest(self.tmpdir() / 'missing')
        # Non-.csv files are ignored by glob('*.csv') and leave the folder empty.
        folder = self.tmpdir()
        (folder / 'notes.txt').write_text('x', encoding='ascii')
        (folder / 'session.json').write_text('{}', encoding='ascii')
        with self.assertRaisesRegex(ValueError, 'need at least one CSV session per folder'):
            manifest(folder)
        # A directory named x.csv is enumerated then rejected by p.is_file().
        folder = self.tmpdir()
        (folder / 'x.csv').mkdir()
        with self.assertRaisesRegex(ValueError, 'regular lowercase .csv files only'):
            manifest(folder)
        # Valid session alongside a directory named x.csv is still rejected.
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(session(66_600_000))
        (folder / 'x.csv').mkdir()
        with self.assertRaisesRegex(ValueError, 'regular lowercase .csv files only'):
            manifest(folder)
        # Non-.csv files next to a valid session are silently ignored.
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(session(66_600_000))
        (folder / 'notes.txt').write_text('x', encoding='ascii')
        self.assertEqual([p.name for p, _, _ in manifest(folder)], ['a.csv'])

    def test_manifest_uppercase_csv_extension_pinned(self):
        # Sharp edge (evaluate.py:28 and :36): on this Windows Python 3.11 runtime
        # Path.glob('*.csv') matches case-insensitively (fnmatch normcase), so a
        # 'b.CSV' file is enumerated and then rejected by p.suffix == '.csv'.
        # On a case-sensitive POSIX glob it would be skipped instead. Pinned to the
        # documented Windows runtime this repo targets.
        folder = self.tmpdir()
        (folder / 'b.CSV').write_bytes(session(66_600_000))
        with self.assertRaisesRegex(ValueError, 'regular lowercase .csv files only'):
            manifest(folder)
        folder = self.tmpdir()
        (folder / 'a.csv').write_bytes(session(66_600_000))
        (folder / 'b.CSV').write_bytes(session(153_000_000))
        with self.assertRaisesRegex(ValueError, 'regular lowercase .csv files only'):
            manifest(folder)

    def test_manifest_session_count_bound(self):
        # 513 empty files: the bound fires at evaluate.py:29 before any file is opened.
        # The check is len(files) < MAX_SESSIONS before append, so the first 512 files
        # are accumulated (512 is admitted) and the 513th trips the bound; the files
        # are never opened, which keeps this case fast and validates ordering too.
        folder = self.tmpdir()
        for i in range(MAX_SESSIONS + 1):
            (folder / f'{i:04d}.csv').write_bytes(b'')
        with self.assertRaisesRegex(ValueError, 'session count exceeds bound'):
            manifest(folder)

    # ---------------------------------------------------------------- hashing
    def test_sha256_helpers_contract(self):
        empty_digest = hashlib.sha256(b'').hexdigest()
        # bounded_file_sha256 (evaluate.py:80-87)
        self.assertEqual(bounded_file_sha256(io.BytesIO(b''), 0), empty_digest)
        self.assertEqual(bounded_file_sha256(io.BytesIO(b''), MAX_SESSION_BYTES), empty_digest)
        self.assertEqual(bounded_file_sha256(io.BytesIO(b'abc'), 3),
                         hashlib.sha256(b'abc').hexdigest())
        with self.assertRaisesRegex(ValueError, 'file exceeds byte bound'):
            bounded_file_sha256(io.BytesIO(b'abc'), 2)
        with self.assertRaisesRegex(ValueError, 'file exceeds byte bound'):
            bounded_file_sha256(io.BytesIO(b'x'), 0)
        # Chunk boundary at 65536 bytes (evaluate.py:83).
        chunk = b'a' * 65536
        self.assertEqual(bounded_file_sha256(io.BytesIO(chunk), 65536),
                         hashlib.sha256(chunk).hexdigest())
        one_more = chunk + b'b'
        self.assertEqual(bounded_file_sha256(io.BytesIO(one_more), 65537),
                         hashlib.sha256(one_more).hexdigest())
        with self.assertRaisesRegex(ValueError, 'file exceeds byte bound'):
            bounded_file_sha256(io.BytesIO(one_more), 65536)
        two_chunks = chunk + chunk
        self.assertEqual(bounded_file_sha256(io.BytesIO(two_chunks), 131072),
                         hashlib.sha256(two_chunks).hexdigest())
        # file_sha256 (evaluate.py:90-92)
        folder = self.tmpdir()
        empty_path = folder / 'empty.bin'
        empty_path.write_bytes(b'')
        self.assertEqual(file_sha256(empty_path), empty_digest)
        payload = bytes(range(256)) * 3 + b'\x00\xff'
        binary_path = folder / 'payload.bin'
        binary_path.write_bytes(payload)
        self.assertEqual(file_sha256(binary_path), hashlib.sha256(payload).hexdigest())

    # -------------------------------------------------------------- aggregate
    def test_aggregate_exact_metrics(self):
        self.assertEqual(aggregate([]), dict(
            days=0, trades=0, wins=0, win_pct=None, win_rate_at_least_90=None,
            net_p=0, end_of_day_drawdown_p=0, return_pct=0.0,
            return_at_least_90=False, positive_days=0, trading_days=0, locked_days=0))
        # Single day: 10 trades, 9 wins -> 90% win rate; +4_500_000 = +90% return.
        self.assertEqual(
            aggregate([day_row(4_500_000, closed=10, wins=9, locked=False)]),
            dict(days=1, trades=10, wins=9, win_pct=90.0, win_rate_at_least_90=True,
                 net_p=4_500_000, end_of_day_drawdown_p=0, return_pct=90.0,
                 return_at_least_90=True, positive_days=1, trading_days=1, locked_days=0))
        # Four-day mix, computed by hand:
        #   net    = 100_000 - 60_000 + 0 + 83_456 = 123_456
        #   closed = 3 + 4 + 0 + 2 = 9, wins = 2 + 1 + 0 + 2 = 5
        #   win_pct = round(100*5/9, 4) = round(55.55555..., 4) = 55.5556
        #   peak/dd: 100_000/0 -> 100_000/60_000 -> 100_000/60_000 -> 123_456/60_000
        #   return_pct = round(123_456*100/5_000_000, 6) = 2.46912
        #   positive_days = 2 (100_000 and 83_456); trading_days = 3 (day 3 closed 0)
        #   locked_days = False + True + 2 + 0 = 3 (bools and ints both sum)
        self.assertEqual(
            aggregate([
                day_row(100_000, closed=3, wins=2, locked=False),
                day_row(-60_000, closed=4, wins=1, locked=True),
                day_row(0, closed=0, wins=0, locked=2),
                day_row(83_456, closed=2, wins=2, locked=0),
            ]),
            dict(days=4, trades=9, wins=5, win_pct=55.5556, win_rate_at_least_90=False,
                 net_p=123_456, end_of_day_drawdown_p=60_000, return_pct=2.46912,
                 return_at_least_90=False, positive_days=2, trading_days=3, locked_days=3))
        # Exact equity-floor boundary with a negative net and 1/7 win rate.
        self.assertEqual(
            aggregate([day_row(-3_750_000, closed=7, wins=1, locked=True)]),
            dict(days=1, trades=7, wins=1, win_pct=14.2857, win_rate_at_least_90=False,
                 net_p=-3_750_000, end_of_day_drawdown_p=3_750_000, return_pct=-75.0,
                 return_at_least_90=False, positive_days=0, trading_days=1, locked_days=1))

    def test_aggregate_rounding_and_threshold_boundaries(self):
        # win_rate_at_least_90 is 10*wins >= 9*closed (evaluate.py:61).
        win_cases = [
            (10, 9, True), (10, 8, False), (20, 18, True), (20, 17, False),
            (1, 1, True), (1, 0, False), (200, 180, True), (200, 179, False),
        ]
        for closed, wins, expected in win_cases:
            with self.subTest(closed=closed, wins=wins):
                self.assertIs(
                    aggregate([day_row(0, closed=closed, wins=wins)])['win_rate_at_least_90'],
                    expected)
        self.assertIsNone(aggregate([day_row(0, closed=0, wins=0)])['win_rate_at_least_90'])
        # win_pct rounding to 4 decimals.
        pct_cases = [(3, 2, 66.6667), (7, 1, 14.2857), (8, 1, 12.5), (16, 1, 6.25),
                     (100, 1, 1.0), (200, 1, 0.5)]
        for closed, wins, expected in pct_cases:
            with self.subTest(closed=closed, wins=wins):
                self.assertEqual(
                    aggregate([day_row(0, closed=closed, wins=wins)])['win_pct'], expected)
        # return_at_least_90 is 10*net >= 9*CAPITAL = 45_000_000 (evaluate.py:63).
        return_cases = [
            (4_500_000, True), (4_499_999, False), (4_500_001, True),
            (0, False), (-1, False),
        ]
        for net_p, expected in return_cases:
            with self.subTest(net_p=net_p):
                self.assertIs(
                    aggregate([day_row(net_p, closed=1, wins=1)])['return_at_least_90'],
                    expected)
        # return_pct rounding to 6 decimals: net*100/5_000_000.
        self.assertEqual(aggregate([day_row(1)])['return_pct'], 0.00002)
        self.assertEqual(aggregate([day_row(-1)])['return_pct'], -0.00002)
        self.assertEqual(aggregate([day_row(7)])['return_pct'], 0.00014)
        self.assertEqual(aggregate([day_row(333_333)])['return_pct'], 6.66666)

    def test_aggregate_equity_floor_and_drawdown(self):
        # Equity floor CAPITAL + net >= 1_250_000, i.e. net >= -3_750_000 (evaluate.py:58).
        with self.assertRaisesRegex(ValueError, 'equity too low for fixed-size sessions'):
            aggregate([day_row(-3_750_001, closed=1, wins=0)])
        # Two days summing exactly to the floor pass; drawdown runs from peak 0.
        result = aggregate([day_row(-2_000_000), day_row(-1_750_000)])
        self.assertEqual(result['net_p'], -3_750_000)
        self.assertEqual(result['end_of_day_drawdown_p'], 3_750_000)
        self.assertEqual(result['return_pct'], -75.0)
        self.assertEqual(result['positive_days'], 0)
        self.assertEqual(result['trading_days'], 2)
        # The floor is checked after every day, so a later recovery cannot rescue a breach.
        with self.assertRaisesRegex(ValueError, 'equity too low for fixed-size sessions'):
            aggregate([day_row(-3_750_001), day_row(5_000_000)])
        # First negative day already yields dd = abs(net) because peak starts at 0.
        self.assertEqual(
            aggregate([day_row(-500, closed=1, wins=0)])['end_of_day_drawdown_p'], 500)
        # Peak ratchets up; drawdown keeps its maximum even after partial recovery.
        #   day1 net -100_000: peak 0, dd 100_000
        #   day2 net +200_000: peak 200_000, dd 100_000
        #   day3 net +149_999: peak 200_000, dd max(100_000, 50_001) = 100_000
        recovered = aggregate([day_row(-100_000), day_row(300_000), day_row(-50_001)])
        self.assertEqual(recovered['net_p'], 149_999)
        self.assertEqual(recovered['end_of_day_drawdown_p'], 100_000)
        self.assertEqual(recovered['positive_days'], 1)
        self.assertEqual(recovered['trading_days'], 3)

    def test_aggregate_flat_guard_and_day_counters(self):
        # flat falsy raises before touching net/equity (evaluate.py:52-53): missing
        # closed/wins keys never surface as KeyError.
        with self.assertRaisesRegex(ValueError, 'open positions invalidate the comparison'):
            aggregate([dict(flat=False, net_p=1)])
        # Guard fires on a later day too.
        with self.assertRaisesRegex(ValueError, 'open positions invalidate the comparison'):
            aggregate([day_row(10), dict(flat=0, closed=1, wins=1, net_p=1, locked=False)])
        # flat guard precedes the equity floor check for the same row.
        with self.assertRaisesRegex(ValueError, 'open positions invalidate the comparison'):
            aggregate([dict(flat=False, closed=1, wins=0, net_p=-9_999_999, locked=False)])
        # Truthy non-bool flat is accepted; zero net is neither a positive nor trading day.
        result = aggregate([dict(flat=1, closed=0, wins=0, net_p=0, locked=False),
                            dict(flat='yes', closed=1, wins=1, net_p=-1, locked=True)])
        self.assertEqual(result['days'], 2)
        self.assertEqual(result['net_p'], -1)
        self.assertEqual(result['positive_days'], 0)
        self.assertEqual(result['trading_days'], 1)
        self.assertEqual(result['locked_days'], 1)

    # -------------------------------------------------------------- bootstrap
    def test_whole_session_bootstrap_reference_parity_and_seed_sensitivity(self):
        # Short inputs: fewer than 2 sessions returns no interval and zero resamples.
        self.assertEqual(whole_session_bootstrap([]), dict(
            seed=BOOTSTRAP_SEED, resamples=0, session_count=0,
            interval_p=None, mean_daily_net_interval_p=None))
        self.assertEqual(whole_session_bootstrap([-5]), dict(
            seed=BOOTSTRAP_SEED, resamples=0, session_count=1,
            interval_p=None, mean_daily_net_interval_p=None))
        self.assertEqual(whole_session_bootstrap([-5], seed=7)['seed'], 7)
        self.assertEqual(whole_session_bootstrap([-5, 9, 3], seed=7)['session_count'], 3)

        # Hand-computable cases with no RNG sensitivity:
        # all equal -> every resample sums to 21.
        self.assertEqual(whole_session_bootstrap([7, 7, 7]), dict(
            seed=BOOTSTRAP_SEED, resamples=10000, session_count=3,
            interval_p=[21, 21], mean_daily_net_interval_p=[7.0, 7.0]))
        # Two sessions: sums are -10 (25%), 0 (50%), 10 (25%); the 0.025/0.975
        # quantiles land on the extremes -10 and 10.
        self.assertEqual(whole_session_bootstrap([5, -5]), dict(
            seed=BOOTSTRAP_SEED, resamples=10000, session_count=2,
            interval_p=[-10, 10], mean_daily_net_interval_p=[-5.0, 5.0]))

        # Parity check against the transcribed algorithm (evaluate.py:137-147).
        small = [1000, -2000, 500]
        self.assertEqual(whole_session_bootstrap(small), bootstrap_reference(small, BOOTSTRAP_SEED))
        # Sharp edge: with count=3 the extreme all-same draws each have probability
        # 1/27 > 0.025, so the quantiles saturate at [-6000, 3000] for any seed.
        self.assertEqual(whole_session_bootstrap(small)['interval_p'], [-6000, 3000])
        self.assertEqual(whole_session_bootstrap(small)['mean_daily_net_interval_p'],
                         [-2000.0, 1000.0])
        self.assertEqual(whole_session_bootstrap(small, seed=7)['interval_p'], [-6000, 3000])

        # Count=10 values where the quantiles do depend on the seed.
        values = [1000, -2000, 500, 750, -1250, 250, 100, -300, 600, -150]
        default = whole_session_bootstrap(values)
        self.assertEqual(default, bootstrap_reference(values, BOOTSTRAP_SEED))
        self.assertEqual(default['seed'], BOOTSTRAP_SEED)
        self.assertEqual(default['resamples'], 10000)
        self.assertEqual(default['session_count'], 10)
        self.assertEqual(default['interval_p'], [-6300, 4550])
        self.assertEqual(default['mean_daily_net_interval_p'], [-630.0, 455.0])
        # Determinism: a second call with the same seed is identical.
        self.assertEqual(whole_session_bootstrap(values), default)
        # Custom seed is honored and changes the quantiles.
        custom = whole_session_bootstrap(values, seed=7)
        self.assertEqual(custom, bootstrap_reference(values, 7))
        self.assertEqual(custom['seed'], 7)
        self.assertEqual(custom['interval_p'], [-6350, 4600])
        self.assertEqual(custom['mean_daily_net_interval_p'], [-635.0, 460.0])
        self.assertNotEqual(custom['interval_p'], default['interval_p'])
        # Structural invariants: sorted bounds within achievable totals, mean = bound/count.
        lower, upper = default['interval_p']
        self.assertLessEqual(lower, upper)
        self.assertGreaterEqual(lower, 10 * min(values))
        self.assertLessEqual(upper, 10 * max(values))
        self.assertEqual(lower % 50, 0)
        self.assertEqual(upper % 50, 0)
        self.assertEqual(default['mean_daily_net_interval_p'], [lower / 10, upper / 10])

    # ---------------------------------------------------------- prebuilt/eval
    def test_evaluate_tick_guard_precedes_manifest(self):
        missing_history = self.tmpdir() / 'missing_history'
        missing_test = self.tmpdir() / 'missing_test'
        for bad_tick in ('5', 5.0, True, False, 0, -1, 10001, None, 10_001):
            with self.subTest(tick=bad_tick):
                with self.assertRaisesRegex(ValueError, 'invalid tick'):
                    evaluate(missing_history, missing_test, bad_tick)
        # Boundary ticks 1 and 10000 pass the tick guard and fail at manifest instead.
        recorded = []
        for good_tick in (1, 10000):
            with self.subTest(tick=good_tick):
                with self.assertRaisesRegex(ValueError,
                                            'need at least one CSV session per folder'):
                    evaluate(missing_history, missing_test, good_tick, on_session=recorded.append)
        self.assertEqual(recorded, [])

    def test_evaluate_manifest_then_overlap_then_prebuilt_order(self):
        history = self.tmpdir()
        (history / 'a.csv').write_bytes(session(66_600_000))   # 1970-01-02
        (history / 'b.csv').write_bytes(session(153_000_000))  # 1970-01-03
        later = self.tmpdir()
        (later / 'a.csv').write_bytes(session(239_400_000))    # 1970-01-04
        empty = self.tmpdir()

        # Empty history folder fails in history manifest before test manifest.
        with self.assertRaisesRegex(ValueError, 'need at least one CSV session per folder'):
            evaluate(empty, later, 5)
        # Empty test folder fails in test manifest before the overlap check.
        with self.assertRaisesRegex(ValueError, 'need at least one CSV session per folder'):
            evaluate(history, empty, 5)
        # Equal boundary date (history last == test first) is rejected.
        same_day = self.tmpdir()
        (same_day / 'a.csv').write_bytes(session(153_000_000))  # 1970-01-03
        with self.assertRaisesRegex(ValueError,
                                    'overlap or leakage between training and test sessions'):
            evaluate(history, same_day, 5)
        # Older test date inside history range is rejected.
        older = self.tmpdir()
        (older / 'a.csv').write_bytes(session(0))               # 1970-01-01
        with self.assertRaisesRegex(ValueError,
                                    'overlap or leakage between training and test sessions'):
            evaluate(history, older, 5)
        # Strictly later test date passes the overlap guard and reaches prebuilt_agent,
        # proving the guard order tick -> history manifest -> test manifest -> overlap
        # -> prebuilt executable lookup.
        self.assert_no_prebuilt_executable()
        with self.assertRaisesRegex(ValueError,
                                    'prebuilt lab agents executable unavailable'):
            prebuilt_agent()
        recorded = []
        with self.assertRaisesRegex(ValueError,
                                    'prebuilt lab agents executable unavailable'):
            evaluate(history, later, 5, on_session=recorded.append)
        self.assertEqual(recorded, [])

    # ------------------------------------------------------------ run_session
    def test_run_session_missing_executable(self):
        folder = self.tmpdir()
        missing = folder / 'no_such_lab_agents.exe'
        self.assertFalse(missing.exists())
        # Sharp edge (evaluate.py:101): Popen consumes the stream's fileno before it
        # resolves the executable, so a BytesIO stream fails with
        # io.UnsupportedOperation('fileno') (an OSError and ValueError subclass)
        # rather than FileNotFoundError.
        with self.assertRaises(io.UnsupportedOperation) as ctx:
            run_session(missing, folder, 5, io.BytesIO(b''))
        self.assertEqual(str(ctx.exception), 'fileno')
        self.assertIsInstance(ctx.exception, OSError)
        self.assertIsInstance(ctx.exception, ValueError)
        # With a real file stream the missing executable surfaces as FileNotFoundError
        # (WinError 2) without spawning anything.
        session_path = folder / 'session.csv'
        session_path.write_bytes(session(66_600_000))
        with session_path.open('rb') as stream:
            with self.assertRaises(FileNotFoundError):
                run_session(missing, folder, 5, stream)


if __name__ == '__main__':
    unittest.main()
