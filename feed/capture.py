"""Read one Upstox V3 top of book for private research. No order transport."""
import argparse
from datetime import datetime, time as local_time
from decimal import Decimal
import getpass
import http.client
import json
import logging
import math
import re
import ssl
import sys
import time
from urllib.parse import parse_qs, urlsplit
import uuid
import warnings
from zoneinfo import ZoneInfo

from google.protobuf.message import DecodeError
from websockets.sync.client import connect
from wire import Envelope


IST = ZoneInfo("Asia/Kolkata")
HEADER = "now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty"
AUTH_PATH = "/v3/feed/market-data-feed/authorize"
WS_PATH = "/market-data-feeder/v3/upstox-developer-api/feeds"
INITIAL, LIVE, INFO, OPEN = 0, 1, 2, 2
LOG = logging.Logger("private-feed")
LOG.disabled = True


class Stop(Exception):
    """Only literal, credential-free reason codes may be printed."""


def need(ok, reason):
    if not ok:
        raise Stop(reason)


def tls():
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.load_default_certs()
    return ctx


def checked_uri(uri):
    need(isinstance(uri, str) and 0 < len(uri) <= 4096
         and all(32 < ord(ch) < 127 for ch in uri) and "#" not in uri, "BAD_URI")
    dst = urlsplit(uri)
    need(dst.scheme == "wss" and re.fullmatch(
        r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.upstox\.com(?::443)?", dst.netloc
    ) and dst.path == WS_PATH, "BAD_DESTINATION")
    query = parse_qs(dst.query, keep_blank_values=True, strict_parsing=True, max_num_fields=2)
    need(set(query) == {"requestId", "code"} and all(
        len(v) == 1 and re.fullmatch(r"[A-Za-z0-9._~-]{1,512}", v[0]) for v in query.values()
    ), "BAD_URI_FIELDS")
    return uri


def authorize():
    need(sys.stdin.isatty() and sys.stderr.isatty(), "TERMINAL_REQUIRED")
    with warnings.catch_warnings():
        warnings.simplefilter("error", getpass.GetPassWarning)
        token = getpass.getpass("Upstox read-only Analytics Token (hidden): ", stream=sys.stderr)
    need(re.fullmatch(r"[A-Za-z0-9._~+/\-=]{16,8192}", token), "BAD_CREDENTIAL_FORMAT")
    # HTTPConnection does not follow redirects, forward credentials or read .netrc.
    conn = http.client.HTTPSConnection("api.upstox.com", timeout=5, context=tls())
    try:
        conn.request("GET", AUTH_PATH, headers={"Accept": "application/json",
                                                "Authorization": "Bearer " + token})
        del token
        res = conn.getresponse()
        need(res.status == 200, "AUTH_FAILED")
        raw = res.read(16385)
        need(len(raw) <= 16384, "AUTH_RESPONSE_TOO_LARGE")
        body = json.loads(raw)
        need(body["status"] == "success", "AUTH_FAILED")
        return checked_uri(body["data"]["authorized_redirect_uri"])
    finally:
        conn.close()


def wall_ms():
    return time.time_ns() // 1_000_000


def session(ms):
    stamp = datetime.fromtimestamp(ms // 1000, IST)
    need(stamp.weekday() < 5 and local_time(9, 15) <= stamp.time() < local_time(15),
         "OUTSIDE_RESEARCH_WINDOW")
    return stamp.date()


def paise(price, tick):
    need(math.isfinite(price) and 0 < price <= 1_000_000, "BAD_PRICE")
    scaled = Decimal(str(price)) * 100
    need(scaled == int(scaled) and int(scaled) % tick == 0, "OFF_TICK")
    return int(scaled)


class Book:
    def __init__(self, key, tick, start):
        need(re.fullmatch(r"NSE_EQ\|INE[A-Z0-9]{8}[0-9]", key), "BAD_INSTRUMENT")
        need(1 <= tick <= 10000, "BAD_TICK")
        self.key, self.tick, self.day = key, tick, session(start)
        self.open = False
        self.last_stamp = (start, 0)
        self.last_quote = None

    def read(self, frame, now):
        need(isinstance(frame, bytes) and 0 < len(frame) <= 65536, "BAD_FRAME")
        try:
            msg = Envelope.FromString(frame)
        except DecodeError:
            raise Stop("BAD_PROTO") from None
        need(0 <= now - msg.ms <= 500, "STALE_OR_FUTURE")
        need(session(now) == session(msg.ms) == self.day, "SESSION_CHANGE")
        need(now >= self.last_stamp[0] and msg.ms >= self.last_stamp[1], "CLOCK_REGRESSION")
        self.last_stamp = now, msg.ms
        if msg.kind == INFO:
            need(not msg.feeds and msg.info.status.get("NSE_EQ") == OPEN, "MARKET_NOT_OPEN")
            self.open = True
            return None
        need(self.open and not msg.HasField("info"), "MISSING_MARKET_STATUS")
        # Upstox's example snapshot is labelled live_feed. Require a full book
        # as the first quote and reject unexpected new initial_feed messages.
        need(msg.kind == LIVE or (msg.kind == INITIAL and self.last_quote is None), "BAD_SEQUENCE")
        need(set(msg.feeds) == {self.key}, "WRONG_INSTRUMENT")
        feed = msg.feeds[self.key]
        levels = feed.full.equity.book.levels
        need(feed.mode in (0, 1) and 1 <= len(levels) <= 5, "MISSING_FULL_BOOK")
        first = levels[0]
        bid, ask = paise(first.bid, self.tick), paise(first.ask, self.tick)
        need(bid < ask and 1 <= first.bq <= 10**9 and 1 <= first.aq <= 10**9, "BAD_TOP")
        quote = msg.ms, bid, ask, first.bq, first.aq
        if quote == self.last_quote:
            return None
        self.last_quote = quote
        return (now, *quote)


def stream(ws, book, seconds):
    req = {"guid": str(uuid.uuid4()), "method": "sub",
           "data": {"mode": "full", "instrumentKeys": [book.key]}}
    ws.send(json.dumps(req, separators=(",", ":")).encode("ascii"))
    started, origin = time.monotonic(), wall_ms()
    rows = 0
    while (left := seconds - (time.monotonic() - started)) > 0:
        try:
            packet = ws.recv(timeout=min(5, left))
        except TimeoutError:
            if left <= 5 and time.monotonic() - started >= seconds:
                break
            raise Stop("RECEIVE_TIMEOUT") from None
        now, elapsed = wall_ms(), time.monotonic() - started
        need(abs((now - origin) - elapsed * 1000) <= 200, "CLOCK_DRIFT")
        row = book.read(packet, now)
        if row:
            if not rows:
                print(HEADER, flush=True)
            print(*row, sep=",", flush=True)
            rows += 1
    need(rows >= 2, "INSUFFICIENT_QUOTES")
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--private-use", action="store_true", required=True)
    parser.add_argument("--instrument", required=True)
    parser.add_argument("--tick-p", type=int, required=True)
    parser.add_argument("--seconds", type=int, default=60)
    args = parser.parse_args()
    try:
        need(1 <= args.seconds <= 1200, "BAD_DURATION")
        book = Book(args.instrument, args.tick_p, wall_ms())
        uri = authorize()
        need(session(wall_ms()) == book.day, "SESSION_CHANGE")
        with connect(uri, ssl=tls(), proxy=None, logger=LOG, compression=None,
                     open_timeout=5, close_timeout=2, max_size=65536, max_queue=4,
                     ping_interval=10, ping_timeout=5) as ws:
            rows = stream(ws, book, args.seconds)
        print("CAPTURE_COMPLETE rows=" + str(rows), file=sys.stderr)
        return 0
    except Stop as exc:
        reason = str(exc)
    except KeyboardInterrupt:
        reason = "INTERRUPTED"
    except Exception:
        # Transport errors may contain a signed URL. Never echo exception details.
        reason = "TRANSPORT_OR_PROTOCOL_FAILURE"
    print("DISCARD_RUN " + reason, file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
