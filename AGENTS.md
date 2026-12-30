# Bitter Memory (`bm`)

Fleet-wide, evidence-backed agent memory written in Blood 0.0.27 (`package.blood`, `workspace.blood`, `src/`, `tests/`).

## Engineering Policy (TigerStyle + DST + Minimal Deps)

- **TigerStyle:** Enforce explicit upper bounds on every loop, framing/line/body read, spool file, batch, summary, and UI response. Assert invariants on both sides of state transitions (paired assertions). Fail closed on invalid input; never swallow errors silently.
- **Minimal dependencies & narrow FFI:** Keep third-party dependencies minimal (`http` and its required `tls.Disabled` provider at runtime; `verify` test-only). Keep the FFI allowlist in `package.blood` exact (no wildcards).
- **DST over unit tests:** Do not add unseeded, mock-heavy unit tests. New behavior in pure logic, spooling, flushing, backfill, L2/L1/L0 storage models, consolidation, UI outline, `why`, or redaction must be covered by seeded Deterministic Simulation Tests (`tests/dst_spool_fleet_tests.blood`, `tests/dst_storage_l0_tests.blood`) using Blood 0.0.27 `std.sim` and `pkg/verify` (`verify.Model`, `verify.property`, `verify.breaks` mutation checks).
- **Native & black-box boundary gates:** `std.sim.SimFs` does not intercept vendored C SQLite FFI or OS process behavior. Keep the native SQLite/OS integration tests and all 22 black-box contract tests in `tests/contract/` green.

## Verification Gates

```sh
blood check
blood lint
blood test tests/dst_spool_fleet_tests.blood tests/dst_storage_l0_tests.blood --engine vm --skip-tag native-cut --seeds 0:32
blood test tests/dst_spool_fleet_tests.blood --engine native --tag native-cut --seeds 0:32
blood test
blood build --release bm.main -o /tmp/bm-check
blood build --release bm.contract.main -o /tmp/bm-contract-check
/tmp/bm-contract-check /tmp/bm-check
rm -f /tmp/bm-check /tmp/bm-contract-check
```
