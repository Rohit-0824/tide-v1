# Tide interface reference

Open **index.html** directly in a current desktop browser. It works offline. The sample account starts signed in with playback paused. Use the exit icon beside **Demo trader** to preview sign in. This is a disposable interface demonstration with no passwords, tokens, external calls, persistent lock or broker access. Reload resets the fictional session. Never make this page the authority for trading or user identity.

## Walkthrough

1. On **Trading desk**, compare the ₹100.06 bid to the ₹100.07 ask. One hundred shares bought at ₹100.00 remain open. Session net is −₹46.48, comprising −₹25.33 realised and −₹21.15 estimated after an immediate sale. Change the chart range or step a quote. Bars below the candles represent average combined best-level quantity, not trading volume.
2. On **Reports**, check the +₹10.80 target exit and −₹36.13 stop exit. Export the two synthetic round trips. On **Strategy**, compare selling at ₹100.10 and ₹100.38. Inspect the assumptions and the research entry conditions.
3. Press **Emergency stop**. Check that 100 shares remain. On **Connections**, simulate an outage. Look for stale prices, an unknown open mark and disabled flattening. Restore the fixture. No entry may start.
4. In **Risk controls**, choose **Flatten position**, confirm the separate simulated sale, then review recovery. The three acknowledgements enable recovery to paused. The loss limit still applies.
5. While flat and paused, enable **Require guaranteed profit** on **Strategy**. On the desk, switch **Replay** to **Paper stream** and press **Run**. No entry should occur. Pause and clear the checkbox to watch synthetic research trades. Both modes use the same repeating fictional instrument. Replay runs at twice the nominal speed. A fresh browser load starts the walkthrough again.

## Implementation map

The visual source is the supplied Stitch system in `E:\3\design\stitch-reference`, particularly the design system, state matrix and home, safety, recovery and returns screens. The prototype adapts these for a smaller workspace. Use the CSS variables at the top of the HTML for colours, spacing and tabular numerals. Icons are inline. Preserve a fixed emergency action, synthetic versus licensed source labels, broker state, IST clock and sign-out access. Collapse navigation at 1040 px and stack panels below 790 px. Support keyboard focus, sign-prefixed amounts, text status and horizontally scrolling tables at narrow widths.

Implement under `desktop/src/desktop-ui/src/`. Reuse `theme.rs`, `format.rs` and `components/shell.rs`. Keep `bridge.rs` as the adapter to authoritative application state. Update `screens.rs` and route handling in `main.rs` one view at a time. Keep the application, risk engine and durable journal in charge of every command. Drive all screens from one sequenced snapshot.

| Screen | Required behaviour in the application |
| --- | --- |
| Sign in and setup | Start signed out. Use the private local account flow from the build plan. Separate local access from broker-hosted authorisation. Hide sensitive account state after logout and preserve risk supervision. |
| Trading desk | Bind mark, equity, quantities, age, spread and strategy status to the same session. Display unavailable values explicitly. Draw only received depth levels. Cache bounded candles and refresh visible widgets on a timer. Emergency events must bypass throttling. |
| Strategy | Show the active policy version and a decision reason from the engine. Reset quote history after gaps. Default to abstention where certainty is required. Revalidate policy changes on commit. |
| Orders | Show accepted, pending, partial, cancelled, rejected, unknown and filled outcomes. Never infer a fill from cancellation, timeout or reconnect. Require reconciliation for unknown state. |
| Reports | Join fills to fees and session ID. Separate realised net, open estimate and estimates awaiting reconciliation. Export only permitted derived records. |
| Risk controls | Persist the emergency latch before acknowledging it. Keep cancellation, position reduction and recovery separate. A confirmed sale request stays pending until verified. Refuse recovery with unresolved exposure, invalid state or missing acknowledgement. |
| Connections | Gate licensed feeds on account rights, broker session, instrument identity, freshness and recovery. Display session expiry without exposing tokens. Remove simulated failure controls from production. Follow the broker reference in the handoff. |

The chart tape advances by 200 ms per event. The JavaScript fixture uses one all-or-none fill attempt on the next quote and an immediate manual sale for demonstration. The fixed order size stays below the illustrative brokerage cap. Use the Rust lab for executable research rules and validation. The separate tape in the browser shares the first two realised results with the lab but has a different clock and path. Never port its timers, synthetic balances, in-memory interlock or fill shortcuts into the engine.
