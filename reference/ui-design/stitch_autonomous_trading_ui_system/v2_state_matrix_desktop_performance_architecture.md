# Vajra Autonomous Trading V5 — Shared Architecture, State Matrix & Acceptance Verification

## 1. Shared V5 JavaScript Module Architecture (`assets/js/`)
All 9 screens share one authoritative, offline-capable `window.Vajra` module architecture (zero external CDN requests, compatible with `http://` and `file://`):

| Module | File | Responsibility |
| :--- | :--- | :--- |
| Routes | `assets/js/vajra-routes.js` | Canonical route map (`Vajra.routes.get`, `Vajra.routes.go`) matching physical workspace folders (`screens/<id>/<Title>.html`). |
| State | `assets/js/vajra-state.js` | Authoritative `vajra-v5-state` store (migrating `vajra-v4-state` / `vajra-v3-state`), `validateLimitsPolicy`, `sanitizeState` (contradictory/missing safety data -> `blocked`; risk-config version mismatch -> `invalidated_risk_change`; emergency lock precedence), `reconnectBroker()` (always returns to `paused`), `updateLimits()` (bumps `limits.version`). |
| Ledger | `assets/js/vajra-ledger.js` | Single timestamped simulated ledger snapshot (`getSnapshot`, `getChartSeries`, `answerQuestion`); separates `fresh`, `stale`, and `unavailable` data states. |
| Eligibility | `assets/js/vajra-eligibility.js` | Shared `evaluateStartResume`, `attemptStartOrResume`, `evaluateLiveAuth` (9-point checklist), and `evaluateRecovery` (`flat` vs `open_positions_review` + 3 commit-time acknowledgements). |
| Dialogs | `assets/js/vajra-dialogs.js` | Viewport-bounded (`max-h-[90vh] overflow-y-auto`), dynamic `Tab`/`Shift+Tab` focus trapping, background `inert`, `Escape` dismissal, and keyboard focus restoration to the triggering element. |
| Preferences | `assets/js/vajra-preferences.js` | Theme/reduced-motion (`Vajra.preferences.apply`, `toggleTheme`, `announce`) and `Vajra.perf.schedule(key, fn, { critical })`. |
| Emergency | `assets/js/vajra-emergency.js` | Single shared Emergency Stop modal (`#emergency-modal`) across all screens with zero developer scenario controls inside it. |
| Dev Evaluation | `assets/js/vajra-dev.js` | Isolated Developer Evaluation Mode (`vajra-v5-dev-mode`) applying coherent full-state fixture snapshots (`first_launch`, `demo_positive`, `demo_negative`, `daily_loss_breached`, `stale_data`, `broker_disconnected`, `emergency_open_pos`, `unavailable_ledger`). |
| App Shell | `assets/js/vajra-shell.js` | Viewport-height sticky sidebar (`lg:h-screen lg:sticky lg:top-0`), header status pills, `data-route` links, Emergency Stop button, theme toggle, and `#dev-eval-host`. |

## 2. State-Transition Matrix

| Current State | Trigger / Action | Guard Conditions | Next State |
| :--- | :--- | :--- | :--- |
| `ready` / `paused` | `attemptStartOrResume()` | `Vajra.eligibility.evaluateStartResume`: `!emergency.active`, `broker === 'connected'`, `marketData === 'fresh'`, `riskEngine === 'active'`, `reconciliation === 'verified'`, `exposureStatus === 'verified'`, valid limits, daily loss & drawdown not reached/breached, valid `liveAuth` if `live_mock` | `running` (or `blocked` if any guard fails) |
| `running` | Click `Pause New Orders` | Always allowed | `paused` |
| `blocked` | `reconnectBroker()` | Broker session restored; never auto-resumes trading | `paused` |
| `any` | `Execute Emergency Stop` | Always allowed from any screen; locks new orders immediately | `emergency_stopped` (`automationLocked = true`) |
| `emergency_stopped` | `evaluateRecovery(state, acks)` | `marketData === 'fresh'`, `riskEngine === 'active'`, `broker === 'connected'`, `reconciliation === 'verified'` & `pendingOrderCount === 0`, `exposureStatus === 'verified'`, and all 3 acknowledgements checked at commit time | `paused` (`flat` or `open_positions_review`) |
| `simulation` | `Authorize Mock Live Mode` | All 9 checklist items pass (including `onboarding.completed`, valid `limits`, `validationDays >= 5`, `!emergency.active`, 2 unpreselected acknowledgements); records `reviewedRiskVersion = limits.version` | `live_mock` |
| `live_mock` | `updateLimits(...)` changes risk limits | `limits.version` increments and `reviewedRiskVersion !== limits.version` | `simulation` (`liveAuth.status = 'invalidated_risk_change'`) |

## 3. Canonical Route Map

| Route Key | Screen | Workspace Path |
| :--- | :--- | :--- |
| `home` | Home | `../home/Home.html` |
| `returns` | Returns | `../returns/Returns.html` |
| `ai` | AI Intelligence | `../ai-intelligence/AIIntelligence.html` |
| `safety` | Safety | `../safety/Safety.html` |
| `settings` | Settings | `../settings/Settings.html` |
| `onboarding` | First-Time Setup | `../onboarding/Onboarding.html` |
| `liveAuth` | Live Trading Authorization | `../live-authorization/LiveAuthorization.html` |
| `emergencyRecovery` | Emergency Stop & Recovery | `../emergency-recovery/EmergencyRecovery.html` |
| `advanced` | Advanced Mode | `../advanced-mode/AdvancedMode.html` |

## 4. V5 Browser & Design Verification Results
- **`design-checker` (`laptop` viewport across all 9 screens)**: `0` rendered errors (overflow, overlap, contrast, wrapping, cross-screen drift).
- **Real Chromium CDP Acceptance Suite over local HTTP server (`/workspace`)**: `14/14` passed, `0` HTTP 404s, `0` external network requests (offline/no-CDN), `0` uncaught page errors:
  1. All 9 routes load with `0` HTTP 404s.
  2. Stale market data blocks `Start` / `Resume`.
  3. Daily loss limit reached/breached blocks `Resume`.
  4. Broker reconnect returns to `paused` (never auto-resumes).
  5. Live Authorization cannot clear an active Emergency Stop lock.
  6. Emergency Recovery cannot report `flat` when open positions remain (`open_positions_review`).
  7. Emergency Recovery requires all 3 acknowledgements at commit time.
  8. Negative-day `Returns` and `AI Intelligence` match the exact same ledger snapshot (`-₹3,420.00`).
  9. Unavailable ledger/market data is never shown as verified (`dataStatus === 'unavailable'`, `totalAccountValue === null`).
  10. Developer Evaluation scenario switches replace the full coherent snapshot.
  11. Risk configuration change increments `limits.version` and invalidates Live Authorization.
  12. Dialogs (`#emergency-modal`) remain operable at 200% zoom (`640×900`) without clipping.
  13. Closing a modal restores keyboard focus to the triggering element (`#hdr-emergency-btn`).
  14. Offline / no-CDN operation verified (`externalRequests = 0`, `pageErrors = 0`).
