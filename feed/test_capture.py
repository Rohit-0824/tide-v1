"""Offline protocol and security regression cases. No API credentials or network."""
import io
import json
import unittest
from unittest.mock import patch, MagicMock

import capture as c


KEY = "NSE_EQ|INE839G01010"
T = 1797222600000  # Monday 10:00 IST
URL = "wss://example.upstox.com" + c.WS_PATH + "?requestId=test&code=temporary"
# Independently packed protobuf wire examples, including omitted default type=0.
STATUS = bytes.fromhex("080218c09ac296a734220c0a0a0a064e53455f45511002")
SNAP = bytes.fromhex("12380a134e53455f45517c494e453833394730313031301221121d0a1b12190a17"
                     "089601110000000000405940186e213333333333435940200118c09ac296a734")
LIVE = bytes.fromhex("080112380a134e53455f45517c494e453833394730313031301221121d0a1b12190a17"
                     "089601113333333333435940186e216666666666465940200118e89ac296a734")


def opened():
    book = c.Book(KEY, 5, T)
    book.read(STATUS, T)
    return book


class CaptureTest(unittest.TestCase):
    def test_wire_and_duplicate(self):
        b = opened()
        self.assertEqual(b.read(SNAP, T), (T, T, 10100, 10105, 150, 110))
        self.assertEqual(b.read(LIVE, T + 40), (T + 40, T + 40, 10105, 10110, 150, 110))
        self.assertIsNone(b.read(LIVE, T + 41))

    def test_open_full_snapshot_and_later_close(self):
        with self.assertRaisesRegex(c.Stop, "MISSING_MARKET_STATUS"):
            c.Book(KEY, 5, T).read(SNAP, T)
        b = opened()
        self.assertTrue(b.read(LIVE, T + 40))
        status = c.Envelope.FromString(STATUS)
        status.ms = T + 40
        status.info.status["NSE_EQ"] = 3
        with self.assertRaisesRegex(c.Stop, "MARKET_NOT_OPEN"):
            b.read(status.SerializeToString(), T + 40)

    def test_bad_frame_and_symbol(self):
        for frame in (b"", b"\xff", "text", SNAP.replace(b"INE8", b"INE9"),
                      c.Envelope(kind=2, ms=T).SerializeToString()):
            with self.subTest(frame=frame), self.assertRaises(c.Stop):
                opened().read(frame, T)
        empty = c.Envelope.FromString(SNAP)
        empty.feeds[KEY].ClearField("full")
        with self.assertRaisesRegex(c.Stop, "MISSING_FULL_BOOK"):
            opened().read(empty.SerializeToString(), T)

    def test_invalid_levels(self):
        for name, value in (("bid", 101.05), ("ask", 100.95), ("ask", 101.07),
                            ("ask", 101.051), ("bq", 0), ("aq", 10**9 + 1),
                            ("bid", float("nan")), ("ask", float("inf"))):
            msg = c.Envelope.FromString(SNAP)
            setattr(msg.feeds[KEY].full.equity.book.levels[0], name, value)
            with self.subTest(name=name, value=value), self.assertRaises(c.Stop):
                opened().read(msg.SerializeToString(), T)

    def test_age_regression_and_repeated_snapshot(self):
        self.assertTrue(opened().read(SNAP, T + 500))
        with self.assertRaisesRegex(c.Stop, "STALE_OR_FUTURE"):
            opened().read(SNAP, T + 501)
        with self.assertRaisesRegex(c.Stop, "STALE_OR_FUTURE"):
            opened().read(LIVE, T)
        b = opened()
        b.read(SNAP, T)
        with self.assertRaisesRegex(c.Stop, "BAD_SEQUENCE"):
            b.read(SNAP, T)
        b.read(LIVE, T + 40)
        with self.assertRaisesRegex(c.Stop, "CLOCK_REGRESSION"):
            b.read(SNAP, T + 50)

    def test_clock_and_session(self):
        for ms in (T - 45 * 60000 - 1, T + 5 * 3600000, T - 86400000):
            with self.assertRaisesRegex(c.Stop, "OUTSIDE"):
                c.Book(KEY, 5, ms)
        self.assertTrue(c.Book(KEY, 5, T - 45 * 60000))
        status = c.Envelope.FromString(STATUS)
        status.ms += 86400000
        with self.assertRaisesRegex(c.Stop, "SESSION_CHANGE"):
            opened().read(status.SerializeToString(), status.ms)
        ws = MagicMock()
        ws.recv.return_value = STATUS
        with patch.object(c, "wall_ms", side_effect=[T, T + 201]), \
                patch.object(c.time, "monotonic", return_value=0), \
                self.assertRaisesRegex(c.Stop, "CLOCK_DRIFT"):
            c.stream(ws, opened(), 2)

    def test_uri(self):
        self.assertEqual(c.checked_uri(URL), URL)
        for uri in (URL.replace("wss", "ws"), URL.replace(".com", ".com.invalid"),
                    URL.replace(".com", ".com:8443"), URL.replace("example", "bad@example"),
                    URL + "#bad", URL.replace("example.", "evil"), URL.replace("v3", "v2"),
                    URL.replace("code=", "token="), URL + "&code=second", URL + "\n"):
            with self.subTest(uri=uri), self.assertRaises((c.Stop, ValueError)):
                c.checked_uri(uri)

    def test_private_authorization_and_no_redirect(self):
        with patch.object(c.sys.stdin, "isatty", return_value=True), \
                patch.object(c.sys.stderr, "isatty", return_value=True), \
                patch.object(c.getpass, "getpass", return_value="synthetic_only_token"), \
                patch.object(c.http.client, "HTTPSConnection") as client:
            conn = client.return_value
            response = conn.getresponse.return_value
            response.status = 200
            response.read.return_value = json.dumps(
                {"status": "success", "data": {"authorized_redirect_uri": URL}}
            ).encode()
            self.assertEqual(c.authorize(), URL)
            self.assertEqual(client.call_args.args, ("api.upstox.com",))
            self.assertTrue(client.call_args.kwargs["context"].check_hostname)
            self.assertEqual(conn.request.call_args.args, ("GET", c.AUTH_PATH))
            response.status = 302
            with self.assertRaisesRegex(c.Stop, "AUTH_FAILED"):
                c.authorize()
            self.assertEqual(conn.request.call_count, 2)
        with patch.object(c.sys.stdin, "isatty", return_value=False), \
                self.assertRaisesRegex(c.Stop, "TERMINAL_REQUIRED"):
            c.authorize()

    def test_stream_csv(self):
        ws = MagicMock()
        ws.recv.side_effect = [STATUS, SNAP, LIVE]
        with patch.object(c, "wall_ms", side_effect=[T, T, T, T + 40]), \
                patch.object(c.time, "monotonic", side_effect=[0, 0, 0, 0, 0, .04, .04, 2]), \
                patch.object(c.sys, "stdout", new_callable=io.StringIO) as out:
            self.assertEqual(c.stream(ws, c.Book(KEY, 5, T), 2), 2)
            self.assertEqual(out.getvalue(), "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty\n"
                             f"{T},{T},10100,10105,150,110\n{T+40},{T+40},10105,10110,150,110\n")
        payload = ws.send.call_args.args[0]
        self.assertIsInstance(payload, bytes)
        self.assertEqual(json.loads(payload)["data"], {"mode": "full", "instrumentKeys": [KEY]})

    def test_silence_disconnect_and_redaction(self):
        ws = MagicMock()
        ws.recv.side_effect = TimeoutError
        with self.assertRaisesRegex(c.Stop, "RECEIVE_TIMEOUT"):
            c.stream(ws, opened(), 60)
        with patch.object(c.sys, "argv", ["capture", "--instrument", KEY, "--tick-p", "5",
                                           "--private-use"]), patch.object(c, "authorize", return_value=URL), \
                patch.object(c, "wall_ms", return_value=T), patch.object(c, "connect") as dial, \
                patch.object(c.sys, "stderr", new_callable=io.StringIO) as err:
            dial.return_value.__enter__.return_value.recv.side_effect = OSError(URL)
            self.assertEqual(c.main(), 2)
            self.assertEqual(dial.call_count, 1)
            self.assertEqual(err.getvalue(), "DISCARD_RUN TRANSPORT_OR_PROTOCOL_FAILURE\n")


if __name__ == "__main__":
    unittest.main()
