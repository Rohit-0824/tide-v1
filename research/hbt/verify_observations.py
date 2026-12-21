"""Independent integer oracle for the seven registered, isolated HBT probes.
This checks observation records, not the HftBacktest runtime or actual P&L.
"""
import argparse
import json
from decimal import Decimal
from pathlib import Path

# Predeclared eligible quantities and exact cost if all eligible shares fill.
# Each probe is an unmodified single buy starting from a flat account.
CASES = {
    "fast_fok": (100, 100, 1_000_000),
    "slow_fok": (100, 0, 0),
    "thin_fok": (100, 0, 0),
    "thin_gtc": (100, 20, 200_000),
    "thin_ioc": (100, 20, 200_000),
    "sweep_fok": (100, 100, 1_000_080),
    "queue_gtx": (3, 2, 19_998),
}
EXPECTED_BLOCKED = ["thin_gtc", "thin_ioc", "sweep_fok", "queue_gtx"]


def integer(value):
    if isinstance(value, bool) or not isinstance(value, (int, Decimal)):
        raise ValueError("quantity is not numeric")
    if isinstance(value, Decimal) and (not value.is_finite() or value != value.to_integral_value()):
        raise ValueError("quantity is not integral")
    return int(value)


def verify(path):
    observations = {}
    summary = None
    with path.open("rb") as source:
        for _ in range(len(CASES) + 1):
            line = source.readline(4097)
            if not line or len(line) > 4096:
                raise ValueError("missing or oversized observation")
            row = json.loads(line, parse_float=Decimal)
            if not isinstance(row, dict):
                raise ValueError("expected observation object")
            if "case" not in row:
                if summary is not None:
                    raise ValueError("duplicate summary")
                summary = row
                continue
            name = row["case"]
            if name not in CASES or name in observations or summary is not None:
                raise ValueError("unexpected, duplicate, or out-of-order probe")
            observations[name] = row
        if source.read(1):
            raise ValueError("extra input after final summary")
    if set(observations) != set(CASES) or summary is None:
        raise ValueError("incomplete probe series")

    blocked = []
    for name, (requested, eligible, oracle_cost) in CASES.items():
        final = observations[name]["at_100ms"]
        position, leaves = integer(final["position"]), integer(final["leaves"])
        last_exec = integer(final["last_exec"])
        if not (0 <= leaves <= requested and 0 <= position <= requested and 0 <= last_exec <= requested):
            raise ValueError(f"{name}: quantity outside order bounds")
        implied = requested - leaves
        if implied != position:
            reason = "POSITION_MISMATCH"
        elif implied > eligible:
            reason = "EXCEEDS_ELIGIBLE_SIZE"
        elif implied != eligible:
            reason = "UNEXPECTED_ELIGIBLE_FILL"
        else:
            reason = "CONTROL"
        if reason != "CONTROL":
            blocked.append(name)
        print(json.dumps({"case": name, "requested": requested,
                          "eligible": eligible, "position": position, "leaves": leaves,
                          "implied": implied, "oracle_eligible_cost_paise": oracle_cost,
                          "reason": reason, "observed_pnl_allowed": False}))
    if blocked != EXPECTED_BLOCKED or summary.get("blocked") != EXPECTED_BLOCKED or summary.get("pnl_allowed") is not False or summary.get("reproduced") != len(CASES):
        raise ValueError("observations differ from predeclared quarantine; review required")
    return blocked


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("observations", type=Path)
    parser.add_argument("--strict", action="store_true")
    args = parser.parse_args()
    try:
        blocked = verify(args.observations)
    except (KeyError, TypeError, ValueError, OSError) as error:
        parser.exit(1, f"Observation verification failed: {error}\n")
    print(json.dumps({"verified_observations": len(CASES), "quarantined": blocked, "pnl_allowed": False}))
    return 2 if args.strict and blocked else 0


if __name__ == "__main__":
    raise SystemExit(main())
