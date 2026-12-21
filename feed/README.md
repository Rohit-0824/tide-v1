# Private Upstox V3 paper feed

This optional Python 3.11 command reads one NSE cash equity, extracts the best displayed bid and ask, and sends plain CSV to the local Rust simulator. It has no order methods. Keep this utility separate from the offline Vajra application. The [Upstox API usage policy](https://upstox.com/developer/api-documentation/api-usage-policy/) allows personal paper use and prohibits sharing this data with other users, including through education or paper trading products. Do not publish a stream, recording or screen containing these quotes.

## Install and test

From the extracted handoff directory in a Windows PowerShell terminal, with Python 3.11 and Rust installed, run the following. The wheel installation needs package access. The tests use synthetic binary messages and mocked connections only.

~~~powershell
python -m venv .venv
.\.venv\Scripts\python.exe -m pip install --only-binary=:all: -r .\feed\requirements.txt
.\.venv\Scripts\python.exe -B -m unittest discover -s feed -v
cargo build --locked --offline --manifest-path .\lab\Cargo.toml
~~~

## Collect during a normal session

1. Confirm your account's current data rights. In the [Upstox developer console](https://account.upstox.com/), use the Analytics tab to obtain a [read-only Analytics Token](https://upstox.com/developer/api-documentation/analytics-token/). Enter only that token in the hidden terminal prompt. Never paste it into chat, a script, an environment variable or the command line. The utility cannot independently attest token scope.
2. Look up an active regular NSE cash equity with lot size one in the current [instrument file](https://upstox.com/developer/api-documentation/instruments/). Verify its applicable tick in **integer paise**. Replace the example key and tick below. This reader accepts only equity keys beginning NSE_EQ|INE. The instrument and tick are operator inputs. Wire-level checks cannot establish that either is currently eligible.
3. Use a synchronized computer clock. Start in the narrower research window from 09:15 inclusive to 15:00 exclusive India time on a weekday. End before the cutoff. A current NORMAL_OPEN status for NSE_EQ is required. The reader has no exchange holiday calendar or per-security halt lookup.

~~~powershell
$key = 'NSE_EQ|INE839G01010'
$tick = 5
.\.venv\Scripts\python.exe -B .\feed\capture.py --instrument $key --tick-p $tick --seconds 60 --private-use | .\lab\target\debug\tide-lab.exe --paper $tick
~~~

The two arguments use the same tick. The lab's paper policy is explicitly selected here. Omit the pipe and everything after it to inspect the private CSV alone. Output begins with the following header after a valid snapshot.

~~~text
now_ms,source_ms,bid_p,ask_p,bid_qty,ask_qty
~~~

Use the run only if the reader prints CAPTURE_COMPLETE on standard error, the lab exits successfully and the lab's final state is FLAT without a lock. A Windows pipeline's final exit code alone can hide a reader failure. DISCARD_RUN, an absent completion marker, UNRESOLVED, or a lock requires review. Keep no partial P&L as evidence. Restart with a fresh session and a new simulated account after investigating. Never splice sessions.

## Transport and stop conditions

The reader makes one direct [authorization GET](https://upstox.com/developer/api-documentation/get-market-data-feed-authorize-v3/) to api.upstox.com using the [SDK's V3 route](https://github.com/upstox/upstox-python/blob/master/upstox_client/api/websocket_api.py). Only the returned single-use WSS URI is used for the socket. The accepted format requires one subdomain of upstox.com, port 443, the documented V3 feeder path and only requestId and code. TLS verifies the peer. The client disables proxy discovery and avoids printing the token, signed URI or transport exception. It does not write a credential or recording file. Avoid debugging and shell transcription around a live credential.

The binary subscription requests full mode for one key. The [Market Data Feed V3 specification](https://upstox.com/developer/api-documentation/v3/get-market-data-feed/) describes a status message followed by a snapshot. As its sample snapshot carries live_feed, this reader accepts initial_feed or live_feed for the first full book. Later quotes must be live_feed. Only the best level is checked and emitted. The wire projection follows the [published protocol buffer schema](https://assets.upstox.com/feed/market-data-feed/v3/MarketDataFeed.proto), SHA-256 f6c32e37320edb95ed1fe1f67ebeeb6f6a96d4edf5cabe9dd1cecb6a4f0e1e53 at review. Recheck protocol changes before updating the projection.

Both clocks use epoch milliseconds. The first is the local time after receiving a frame. The second is the provider's currentTs message time. It does not certify the last order-book update time or transport latency. Reject future timestamps, age above 500 ms, time regression, clock drift above 200 ms relative to the monotonic timer, malformed frames, invalid or crossed top levels and off-tick prices. Exact duplicate quotes with the same provider timestamp are suppressed. The lab independently handles quote gaps.

Choose 1 to 1200 seconds. The reader requires at least two valid quote rows. Authorization and socket open timeouts are five seconds each. A receive timeout before the final duration limit or a disconnect stops the reader without retries. No synthetic time adjustment, fill generation, disk archive or automated account login occurs here. Displayed quantities do not establish queue position, available liquidity at arrival, order fills or profitability.

## Verification scope

The offline suite covers binary decoding, status and session gates, age and timestamp boundaries, price and quantity rejection, duplicate suppression, destination restrictions, failed authorization, timeout, disconnect redaction and CSV shape. A real account, issued URI and market session have not been tested. If the broker changes its URI or protocol, verify the new contract against the official pages before changing the reader.
