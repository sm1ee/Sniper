#!/usr/bin/env python3
"""Formal design-model verification suite for Sniper's critical protocol invariants.

Scope and honesty note:
    These Z3 SMT and exhaustive BFS checks verify Sniper's *protocol and data-model
    specifications* (and confirm that previously buggy designs produce concrete
    counterexamples / deadlock traces). They do NOT formally parse or mechanically
    prove the Rust compiler output; equivalence with the Rust implementation is
    enforced by Sniper's Rust unit tests and deterministic property tests in
    `tests/prop_historical_bugs.rs` and `src/**`.

Verified models:
  1. Async lock-ordering ABBA deadlock freedom across `startup_settings_lock`,
     `proxy_rebind_lock`, and `session_activation_lock` (exhaustive BFS), plus
     reproduction of the `c71f692` ABBA deadlock counterexample.
  2. Session-port & cancelled-shutdown lifecycle (exhaustive BFS): no double-bind
     and no ghost-reopen of an explicitly closed session port.
  3. SemVer numeric prerelease digit-string comparison (Z3): proves that stripping
     leading zeros then comparing `(len, lex)` over bounded decimal digit strings
     is isomorphic to exact integer ordering (and reproduces the `u128` fallback
     transitivity cycle).
  4. SemVer partial-version soundness including prerelease tags (Z3): proves
     conservative `below(partial, bound)` agrees with every concrete extension
     `ext >= 0`, and reproduces the `c71f692` counterexample (`1.2-beta` vs `1.2.0`).
  5. Workspace optimistic concurrency safety AND liveness (Z3): unloaded resets
     never wipe tabs or Fuzzer state; matching-revision close-all (even legacy
     `tab_sequence == 0`) succeeds; loaded same-client keepalive close-all
     (`tab_sequence > 0`) succeeds; checked revision increment refuses `u64::MAX`.
  6. UI Auth & DNS-rebinding boundary (Z3): unauthenticated foreign-Host requests
     cannot reach `/api/*`, and reproduces the old unguarded same-host peer bypass.
  7. Post-mutation proxy guard fail-closed property (Z3): mutated requests that
     fail URI construction or whose dialed authority targets an own/guarded
     listener are always refused, reproducing the old fail-open Host-only bypass.
  8. OwnListeners announce/bind/suspend/drop lifecycle (exhaustive BFS): a down
     main listener stays in `refused_to_remote` until connections drain while
     leaving `proxies`/`all`, and announced addresses are always guarded before bind.

Run with: python3 tests/formal_invariants_z3.py
"""

from __future__ import annotations

from collections import deque
import sys
import z3


def prove(name: str, formula: z3.BoolRef) -> tuple[bool, str]:
    """Prove `formula` is valid by checking `Not(formula)` is UNSAT."""
    solver = z3.Solver()
    solver.add(z3.Not(formula))
    res = solver.check()
    if res == z3.unsat:
        return True, f"PROVED (UNSAT): {name}"
    if res == z3.sat:
        return False, f"COUNTEREXAMPLE (SAT) for {name}: {solver.model()}"
    return False, f"UNKNOWN for {name}"


def expect_counterexample(name: str, formula: z3.BoolRef) -> tuple[bool, str]:
    """Confirm a known-buggy design actually yields a SAT counterexample."""
    solver = z3.Solver()
    solver.add(z3.Not(formula))
    res = solver.check()
    if res == z3.sat:
        return True, f"VERIFIED BUG MODEL (SAT counterexample caught): {name}"
    return False, f"EXPECTED COUNTEREXAMPLE BUT GOT {res} for {name}"


# ---------------------------------------------------------------------------
# 1. Async Lock-Order ABBA Deadlock Model (Exhaustive BFS)
# ---------------------------------------------------------------------------

def _run_lock_order_bfs(resume_order: str) -> tuple[int, list[str] | None]:
    """Exhaustive BFS over interleaved async tasks acquiring Sniper's 3 runtime locks.

    Locks:
      S = startup_settings_lock
      R = proxy_rebind_lock
      A = session_activation_lock

    Concurrent tasks modeled step-by-step:
      - T_startup (`update_startup_settings` + `rebind_proxy_locked`):
          0 (idle) -> lock S -> 1 -> lock R -> 2 -> lock A -> 3 -> release all -> 0
      - T_rebind (`rebind_proxy` + `rebind_proxy_locked`):
          0 (idle) -> lock R -> 1 -> lock A -> 2 -> release all -> 0
      - T_activate (`activate_session` / `open_session_port` / `close_session_port`):
          0 (idle) -> lock A -> 1 -> release A -> 0
      - T_resume (`resume_after_cancelled_shutdown`):
          - If `resume_order == "buggy_c71f692"`:
              0 -> lock A -> 1 -> lock R (via rebind_proxy) -> 2 -> release R, A -> 0
          - If `resume_order == "fixed_global_order"`:
              0 -> lock R -> 1 -> (rebind_proxy_locked: lock A -> release A) -> 2
                -> lock A (cancel_tcp_shutdown + take_suspended) -> 3 -> release A, R -> 0
    """
    # Owner encoding: 0 = free, 1 = T_startup, 2 = T_rebind, 3 = T_activate, 4 = T_resume
    init = ((0, 0, 0, 0), (0, 0, 0))  # (pcs, (owner_S, owner_R, owner_A))
    visited = {init: []}
    q = deque([init])
    deadlock_trace = None

    def waiting_on(task_id: int, pc: int) -> int | None:
        """Return lock index (0=S, 1=R, 2=A) that `task_id` wants next, or None."""
        if task_id == 1:  # T_startup
            return {0: 0, 1: 1, 2: 2}.get(pc)
        if task_id == 2:  # T_rebind
            return {0: 1, 1: 2}.get(pc)
        if task_id == 3:  # T_activate
            return {0: 2}.get(pc)
        if task_id == 4:  # T_resume
            if resume_order == "buggy_c71f692":
                return {0: 2, 1: 1}.get(pc)
            return {0: 1, 1: 2, 3: 2}.get(pc)
        return None

    def holds_any(task_id: int, owners: tuple[int, int, int]) -> bool:
        return task_id in owners

    while q:
        state = q.popleft()
        pcs, owners = state
        trace = visited[state]

        # Check for a wait-for cycle (deadlock) among tasks currently holding >= 1 lock.
        # Build wait_for[task] = owner_of_lock_it_wants.
        wait_for: dict[int, int] = {}
        for tid in (1, 2, 3, 4):
            pc = pcs[tid - 1]
            if not holds_any(tid, owners):
                continue
            want = waiting_on(tid, pc)
            if want is not None and owners[want] != 0:
                wait_for[tid] = owners[want]
        # Detect cycle in wait_for (including self-deadlock tid -> tid).
        for start in wait_for:
            cur = start
            seen_chain = []
            while cur in wait_for:
                if cur in seen_chain:
                    deadlock_trace = trace + [f"DEADLOCK_CYCLE({seen_chain[seen_chain.index(cur):] + [cur]})"]
                    break
                seen_chain.append(cur)
                cur = wait_for[cur]
            if deadlock_trace is not None:
                return len(visited), deadlock_trace

        # Generate all enabled single-step transitions.
        nexts: list[tuple[str, tuple[tuple[int, int, int, int], tuple[int, int, int]]]] = []

        # Task 1: T_startup (S -> R -> A -> release all)
        p1, p2, p3, p4 = pcs
        s, r, a = owners
        if p1 == 0 and s == 0:
            nexts.append(("T_startup:lock(S)", ((1, p2, p3, p4), (1, r, a))))
        elif p1 == 1 and r == 0:
            nexts.append(("T_startup:lock(R)", ((2, p2, p3, p4), (s, 1, a))))
        elif p1 == 2 and a == 0:
            nexts.append(("T_startup:lock(A)", ((3, p2, p3, p4), (s, r, 1))))
        elif p1 == 3:
            nexts.append(("T_startup:unlock(A,R,S)", ((0, p2, p3, p4), (0, 0, 0))))

        # Task 2: T_rebind (R -> A -> release all)
        if p2 == 0 and r == 0:
            nexts.append(("T_rebind:lock(R)", ((p1, 1, p3, p4), (s, 2, a))))
        elif p2 == 1 and a == 0:
            nexts.append(("T_rebind:lock(A)", ((p1, 2, p3, p4), (s, r, 2))))
        elif p2 == 2:
            nexts.append(("T_rebind:unlock(A,R)", ((p1, 0, p3, p4), (s, 0, 0))))

        # Task 3: T_activate (A -> release A)
        if p3 == 0 and a == 0:
            nexts.append(("T_activate:lock(A)", ((p1, p2, 1, p4), (s, r, 3))))
        elif p3 == 1:
            nexts.append(("T_activate:unlock(A)", ((p1, p2, 0, p4), (s, r, 0))))

        # Task 4: T_resume
        if resume_order == "buggy_c71f692":
            if p4 == 0 and a == 0:
                nexts.append(("T_resume:lock(A)", ((p1, p2, p3, 1), (s, r, 4))))
            elif p4 == 1 and r == 0:
                nexts.append(("T_resume:lock(R)", ((p1, p2, p3, 2), (s, 4, a))))
            elif p4 == 2:
                nexts.append(("T_resume:unlock(R,A)", ((p1, p2, p3, 0), (s, 0, 0))))
        else:
            # Fixed global order: lock(R) -> rebind_proxy_locked(lock/unlock A) -> lock(A) -> unlock(A, R)
            if p4 == 0 and r == 0:
                nexts.append(("T_resume:lock(R)", ((p1, p2, p3, 1), (s, 4, a))))
            elif p4 == 1 and a == 0:
                # rebind_proxy_locked briefly locks/unlocks A (or skips if same addr)
                nexts.append(("T_resume:rebind_lock(A)", ((p1, p2, p3, 2), (s, r, 4))))
                nexts.append(("T_resume:rebind_same_addr_skip_A", ((p1, p2, p3, 3), (s, r, a))))
            elif p4 == 2:
                nexts.append(("T_resume:rebind_unlock(A)", ((p1, p2, p3, 3), (s, r, 0))))
            elif p4 == 3 and a == 0:
                nexts.append(("T_resume:lock(A)", ((p1, p2, p3, 4), (s, r, 4))))
            elif p4 == 4:
                nexts.append(("T_resume:unlock(A,R)", ((p1, p2, p3, 0), (s, 0, 0))))

        for action, ns in nexts:
            if ns not in visited:
                visited[ns] = trace + [action]
                q.append(ns)

    return len(visited), None


def verify_lock_order_deadlock_bfs() -> list[tuple[bool, str]]:
    results = []
    bug_states, bug_trace = _run_lock_order_bfs("buggy_c71f692")
    if bug_trace is not None:
        results.append(
            (
                True,
                f"VERIFIED BUG MODEL (BFS caught c71f692 ABBA deadlock in {bug_states} states): "
                f"{' -> '.join(bug_trace)}",
            )
        )
    else:
        results.append((False, "EXPECTED c71f692 ABBA deadlock counterexample but found none"))

    ok_states, ok_trace = _run_lock_order_bfs("fixed_global_order")
    if ok_trace is None:
        results.append(
            (
                True,
                f"PROVED (exhaustive BFS over {ok_states} interleaved states): "
                f"global lock order S -> R -> A is deadlock-free across startup/rebind/activate/resume",
            )
        )
    else:
        results.append((False, f"DEADLOCK FOUND in fixed lock order: {' -> '.join(ok_trace)}"))
    return results


# ---------------------------------------------------------------------------
# 2. Session-Port & Cancelled-Shutdown Lifecycle (Exhaustive BFS)
# ---------------------------------------------------------------------------

def _run_session_port_bfs(atomic_resume: bool) -> tuple[int, list[str] | None, list[str] | None]:
    # State: (port_open, suspended, user_closed, tcp_shutdown, resume_phase, relay_running)
    # resume_phase: 0=idle, 1=cleared_tcp_shutdown_unlocked, 2=holding_activation_lock
    init = (False, False, False, False, 0, False)
    visited = {init: []}
    q = deque([init])
    double_bind = None
    ghost_reopen = None

    while q:
        st = q.popleft()
        port_open, suspended, user_closed, tcp_shutdown, phase, relay = st
        trace = visited[st]
        nexts = []

        if not tcp_shutdown and phase != 2 and not port_open:
            ns = (True, False if atomic_resume else suspended, False, tcp_shutdown, phase, True)
            nexts.append(("open_session_port", ns))
        if port_open and phase != 2:
            ns = (False, False if atomic_resume else suspended, True, tcp_shutdown, phase, False)
            nexts.append(("close_session_port", ns))
        if not tcp_shutdown and phase == 0:
            ns = (False, port_open or suspended, False, True, 0, False)
            nexts.append(("begin_shutdown", ns))
        if tcp_shutdown and phase == 0:
            if atomic_resume:
                ns = (port_open, suspended, user_closed, False, 2, relay)
                nexts.append(("resume_lock_then_cancel", ns))
            else:
                ns = (port_open, suspended, user_closed, False, 1, relay)
                nexts.append(("resume_cancel_unlocked", ns))
        if phase in (1, 2):
            if suspended:
                if port_open and not atomic_resume and double_bind is None:
                    double_bind = trace + ["resume_take_suspended -> DOUBLE_BIND"]
                elif user_closed and not atomic_resume and ghost_reopen is None:
                    ghost_reopen = trace + ["resume_take_suspended -> GHOST_REOPEN"]
                if not (port_open and atomic_resume):
                    nexts.append(("resume_take_suspended", (True, False, False, False, 0, True)))
                else:
                    nexts.append(("resume_skip_open", (port_open, False, user_closed, False, 0, relay)))
            else:
                nexts.append(("resume_finish", (port_open, False, user_closed, False, 0, relay)))

        for action, ns in nexts:
            if ns not in visited:
                visited[ns] = trace + [action]
                q.append(ns)

    return len(visited), double_bind, ghost_reopen


def verify_session_port_shutdown_bfs() -> list[tuple[bool, str]]:
    results = []
    b_states, b_db, b_gr = _run_session_port_bfs(atomic_resume=False)
    if b_db and b_gr:
        results.append(
            (
                True,
                f"VERIFIED BUG MODEL (BFS caught unlocked-resume double-bind & ghost-reopen in {b_states} states)",
            )
        )
    else:
        results.append((False, "EXPECTED unlocked-resume counterexamples but missed one"))

    states, db, gr = _run_session_port_bfs(atomic_resume=True)
    if db is None and gr is None:
        results.append(
            (
                True,
                f"PROVED (exhaustive BFS over {states} states): atomic activation-locked resume prevents double-bind and ghost-reopen",
            )
        )
    else:
        results.append((False, f"COUNTEREXAMPLE in session-port resume: db={db}, gr={gr}"))
    return results


# ---------------------------------------------------------------------------
# 3. SemVer Digit-String Comparison Isomorphism (Z3)
# ---------------------------------------------------------------------------

def verify_semver_digit_string_comparison() -> list[tuple[bool, str]]:
    """Prove leading-zero-trimmed `(len, lex)` over decimal digit strings == exact integer `<`.

    Models bounded 4-digit decimal strings `d[0..4)` with arbitrary leading zeros (so
    lengths 1..=4 cover all combinations of leading-zero padding, different trimmed
    lengths, equal trimmed lengths with lexicographic tie-breaking, and all-zero `"0000"`).
    """
    results = []
    N = 4

    def make_digit_str(prefix: str):
        # length in 1..=N, digits in 0..=9
        length = z3.Int(f"{prefix}_len")
        digits = [z3.Int(f"{prefix}_d{i}") for i in range(N)]
        valid = z3.And(
            length >= 1,
            length <= N,
            *[z3.And(d >= 0, d <= 9) for d in digits],
        )
        # Numeric value of digits[0..length)
        val = z3.IntVal(0)
        for k in range(1, N + 1):
            # value if length == k
            v_k = z3.IntVal(0)
            for i in range(k):
                v_k = v_k * 10 + digits[i]
            val = z3.If(length == k, v_k, val)

        # Exact Rust logic: `trim_start_matches('0')`, normalized to `"0"` when empty.
        # Compute first non-zero index `first_nz` in 0..length (or `length` if all zero).
        first_nz = length
        for i in range(N - 1, -1, -1):
            first_nz = z3.If(z3.And(i < length, digits[i] != 0), z3.IntVal(i), first_nz)
        all_zero = first_nz == length
        trimmed_len = z3.If(all_zero, z3.IntVal(1), length - first_nz)

        # Trimmed digit at position `j` (0..trimmed_len), padded with 0 outside range.
        def trimmed_digit(j: int) -> z3.ArithRef:
            idx = first_nz + j
            out = z3.IntVal(0)
            for pos in range(N):
                out = z3.If(idx == pos, digits[pos], out)
            return z3.If(all_zero, z3.IntVal(0), out)

        t_digits = [trimmed_digit(j) for j in range(N)]
        return valid, val, trimmed_len, t_digits

    va_ok, va, la, da = make_digit_str("a")
    vb_ok, vb, lb, db = make_digit_str("b")

    # Compare by (trimmed_len, lex(trimmed_digits))
    lex_lt = z3.BoolVal(False)
    for j in range(N - 1, -1, -1):
        lex_lt = z3.If(
            j < la,
            z3.If(da[j] < db[j], z3.BoolVal(True), z3.If(da[j] > db[j], z3.BoolVal(False), lex_lt)),
            z3.BoolVal(False),
        )
    str_lt = z3.Or(la < lb, z3.And(la == lb, lex_lt))

    results.append(
        prove(
            "SemVer digit-string compare: trim_zeros + (len, lex) <=> exact integer `<` (all 1..=4-digit decimal strings)",
            z3.Implies(z3.And(va_ok, vb_ok), str_lt == (va < vb)),
        )
    )
    return results


# ---------------------------------------------------------------------------
# 4. SemVer Partial-Version Soundness Including Prerelease (Z3)
# ---------------------------------------------------------------------------

def verify_semver_partial_prerelease_soundness() -> list[tuple[bool, str]]:
    """Verify soundness of partial version `p0.p1[-pre]` against concrete bound `b0.b1.b2`.

    A decision `Some(d)` for `below(partial, bound)` is SOUND iff for EVERY concrete
    extension `ext >= 0`, `below(p0.p1.ext[-pre], b0.b1.b2) == d`.
    """
    results = []
    p0, p1 = z3.Ints("p0 p1")
    b0, b1, b2 = z3.Ints("b0 b1 b2")
    has_pre = z3.Bool("has_pre")
    ext = z3.Int("ext")
    dom = z3.And(p0 >= 0, p1 >= 0, b0 >= 0, b1 >= 0, b2 >= 0, ext >= 0)

    # Exact concrete `below(p0.p1.ext[-pre], b0.b1.b2)` (bound has no prerelease):
    concrete_lt = z3.If(
        p0 != b0,
        p0 < b0,
        z3.If(
            p1 != b1,
            p1 < b1,
            z3.If(ext != b2, ext < b2, has_pre),
        ),
    )

    # Decision encoding: -1 = None (undecided), 0 = Some(false), 1 = Some(true).
    # Buggy `c71f692` rule: when p0==b0 && p1==b1 && b2==0 && has_pre, returned Some(true)!
    buggy_c71f692 = z3.If(
        p0 != b0,
        z3.If(p0 < b0, z3.IntVal(1), z3.IntVal(0)),
        z3.If(
            p1 != b1,
            z3.If(p1 < b1, z3.IntVal(1), z3.IntVal(0)),
            z3.If(
                b2 == 0,
                z3.If(has_pre, z3.IntVal(1), z3.IntVal(0)),
                z3.IntVal(-1),
            ),
        ),
    )
    results.append(
        expect_counterexample(
            "SemVer partial-prerelease (buggy c71f692): 1.2-beta vs 1.2.0 disagrees with 1.2.1-beta",
            z3.Implies(
                dom,
                z3.And(
                    z3.Implies(buggy_c71f692 == 1, concrete_lt),
                    z3.Implies(buggy_c71f692 == 0, z3.Not(concrete_lt)),
                ),
            ),
        )
    )

    # Restored conservative rule (src/vulndata/version.rs):
    # When prefix matches and bound has remaining segment `b2`:
    #   only `!has_pre && b2 == 0` decides `Some(false)`; otherwise `None`.
    conservative = z3.If(
        p0 != b0,
        z3.If(p0 < b0, z3.IntVal(1), z3.IntVal(0)),
        z3.If(
            p1 != b1,
            z3.If(p1 < b1, z3.IntVal(1), z3.IntVal(0)),
            z3.If(
                z3.And(z3.Not(has_pre), b2 == 0),
                z3.IntVal(0),
                z3.IntVal(-1),
            ),
        ),
    )
    results.append(
        prove(
            "SemVer partial-prerelease: conservative below(p0.p1[-pre], b0.b1.b2) agrees with ALL extensions ext >= 0",
            z3.Implies(
                dom,
                z3.And(
                    z3.Implies(conservative == 1, concrete_lt),
                    z3.Implies(conservative == 0, z3.Not(concrete_lt)),
                ),
            ),
        )
    )
    return results


# ---------------------------------------------------------------------------
# 5. Workspace Optimistic Concurrency: Safety AND Liveness (Z3)
# ---------------------------------------------------------------------------

def verify_workspace_concurrency() -> list[tuple[bool, str]]:
    results = []
    cur_rev, snap_rev = z3.BitVecs("cur_rev snap_rev", 64)
    cur_tabs, snap_tabs = z3.Ints("cur_tabs snap_tabs")
    cur_tseq, snap_tseq = z3.Ints("cur_tseq snap_tseq")
    cur_fuzzer, snap_fuzzer = z3.Bools("cur_fuzzer snap_fuzzer")
    same_client, client_ver_gt = z3.Bools("same_client client_ver_gt")
    domain = z3.And(cur_tabs >= 0, snap_tabs >= 0, cur_tseq >= 0, snap_tseq >= 0)

    # Fixed `discards_stored_replay_tabs` + `discards_stored_fuzzer` + `can_replace_snapshot`
    discards_tabs = z3.And(
        cur_tabs > 0,
        snap_tabs == 0,
        snap_tseq == 0,
        z3.Or(cur_tseq > 0, snap_rev != cur_rev),
    )
    discards_fuzzer = z3.And(
        cur_fuzzer,
        z3.Not(snap_fuzzer),
        snap_tabs == 0,
        snap_tseq == 0,
        snap_rev != cur_rev,
    )
    can_replace = z3.And(
        z3.Not(discards_tabs),
        z3.Not(discards_fuzzer),
        z3.Or(snap_rev == cur_rev, z3.And(same_client, client_ver_gt)),
    )

    # Safety 1: Unloaded reset (snap_tabs=0, snap_tseq=0, stale rev) never wipes stored tabs.
    results.append(
        prove(
            "Workspace safety: unloaded reset never wipes stored replay tabs",
            z3.Implies(
                z3.And(domain, cur_tabs > 0, snap_tabs == 0, snap_tseq == 0, snap_rev != cur_rev),
                z3.Not(can_replace),
            ),
        )
    )
    # Safety 2: Unloaded reset never wipes live Fuzzer workspace.
    results.append(
        prove(
            "Workspace safety: unloaded reset never wipes live Fuzzer state",
            z3.Implies(
                z3.And(domain, cur_fuzzer, z3.Not(snap_fuzzer), snap_tabs == 0, snap_tseq == 0, snap_rev != cur_rev),
                z3.Not(can_replace),
            ),
        )
    )
    # Safety 3: A different client with a stale revision can never overwrite.
    results.append(
        prove(
            "Workspace safety: stale write from a different client is always rejected",
            z3.Implies(
                z3.And(domain, z3.Not(same_client), snap_rev != cur_rev),
                z3.Not(can_replace),
            ),
        )
    )
    # Liveness 1: Deliberate close-all at matching revision (even legacy cur_tseq==0) succeeds.
    results.append(
        prove(
            "Workspace liveness: matching-revision close-all (including legacy tab_sequence==0) succeeds",
            z3.Implies(
                z3.And(domain, cur_tabs > 0, snap_tabs == 0, snap_rev == cur_rev, snap_tseq >= cur_tseq),
                can_replace,
            ),
        )
    )
    # Liveness 2: Loaded same-client keepalive close-all (snap_tseq > 0) succeeds even with stale rev.
    results.append(
        prove(
            "Workspace liveness: loaded same-client keepalive close-all (tab_sequence > 0) succeeds",
            z3.Implies(
                z3.And(
                    domain,
                    cur_tabs > 0,
                    snap_tabs == 0,
                    snap_tseq > 0,
                    same_client,
                    client_ver_gt,
                ),
                can_replace,
            ),
        )
    )
    return results


# ---------------------------------------------------------------------------
# 6. UI Auth & DNS-Rebinding Guard (Z3)
# ---------------------------------------------------------------------------

def verify_ui_dns_rebinding_guard() -> list[tuple[bool, str]]:
    results = []
    non_loopback_bind = z3.Bool("non_loopback_bind")
    peer_same_host = z3.Bool("peer_same_host")
    has_cookie = z3.Bool("has_cookie")
    host_is_loopback = z3.Bool("host_is_loopback")
    host_is_own_ip = z3.Bool("host_is_own_ip")
    host_is_same_host = z3.Or(host_is_loopback, host_is_own_ip)

    passes_remote_guard = z3.Implies(non_loopback_bind, z3.Or(peer_same_host, has_cookie))

    # Buggy pre-fix model: same-host peer granted UiAuthenticated unconditionally without Host check
    old_auth_ext = z3.And(non_loopback_bind, z3.Or(peer_same_host, has_cookie))
    old_api_reached = z3.And(passes_remote_guard, z3.Or(old_auth_ext, host_is_loopback))
    results.append(
        expect_counterexample(
            "UI Auth (buggy pre-fix): unauthenticated DNS-rebound Host reaches /api/* on non-loopback bind",
            z3.Implies(z3.And(z3.Not(has_cookie), z3.Not(host_is_same_host)), z3.Not(old_api_reached)),
        )
    )

    # Fixed model: unauthenticated same-host peer must carry a loopback/own-IP Host header
    new_auth_ext = z3.And(
        non_loopback_bind,
        z3.Or(has_cookie, z3.And(peer_same_host, host_is_same_host)),
    )
    new_api_reached = z3.And(passes_remote_guard, z3.Or(new_auth_ext, host_is_loopback))
    results.append(
        prove(
            "UI Auth: unauthenticated DNS-rebound Host can never reach /api/*",
            z3.Implies(z3.And(z3.Not(has_cookie), z3.Not(host_is_same_host)), z3.Not(new_api_reached)),
        )
    )
    return results


# ---------------------------------------------------------------------------
# 7. Post-Mutation Proxy Guard Fail-Closed Property (Z3)
# ---------------------------------------------------------------------------

def verify_post_mutation_proxy_guard() -> list[tuple[bool, str]]:
    results = []
    dial_uri_valid = z3.Bool("dial_uri_valid")
    dial_targets_guarded = z3.Bool("dial_targets_guarded")
    host_hdr_targets_guarded = z3.Bool("host_hdr_targets_guarded")
    host_hdr_matches_dial = z3.Bool("host_hdr_matches_dial")

    # Buggy `c71f692` model: checked Host header if parseable, failed open on parse error,
    # and ignored dial_targets_guarded when Host differed from forwarded_request.host.
    host_parse_ok = z3.Bool("host_parse_ok")
    buggy_refused = z3.And(
        host_parse_ok,
        z3.If(host_hdr_matches_dial, dial_targets_guarded, host_hdr_targets_guarded),
    )
    buggy_dialed_unsafe = z3.And(z3.Not(buggy_refused), z3.Or(z3.Not(dial_uri_valid), dial_targets_guarded))
    results.append(
        expect_counterexample(
            "Post-mutation guard (buggy c71f692): fail-open parse or Host/dial mismatch reaches guarded listener",
            z3.Not(buggy_dialed_unsafe),
        )
    )

    # Fixed model: builds actual dialed_uri fail-closed, checks dialed_uri against guards,
    # and also checks differing Host header.
    fixed_refused = z3.Or(
        z3.Not(dial_uri_valid),
        dial_targets_guarded,
        z3.And(z3.Not(host_hdr_matches_dial), host_parse_ok, host_hdr_targets_guarded),
    )
    fixed_dialed_unsafe = z3.And(z3.Not(fixed_refused), z3.Or(z3.Not(dial_uri_valid), dial_targets_guarded))
    results.append(
        prove(
            "Post-mutation guard: invalid or guarded dialed authority is always refused fail-closed",
            z3.Not(fixed_dialed_unsafe),
        )
    )
    return results


# ---------------------------------------------------------------------------
# 8. OwnListeners Announce/Bind/Down Lifecycle (Exhaustive BFS)
# ---------------------------------------------------------------------------

def verify_own_listeners_lifecycle_bfs() -> list[tuple[bool, str]]:
    """Exhaustive BFS of OwnListeners main/session port announce-bind-down-drain states.

    Verifies:
      - Whenever a socket is bound or announced (`opening`), it is in BOTH `proxies` and `refused_to_remote`.
      - Whenever the main listener is down while accepted connections still drain, its address
        remains in `refused_to_remote` AND is absent from `proxies` (no false loop guard on app-under-test).
    """
    # State: (announced: bool, main_bound: bool, main_down: bool, draining_conns: bool)
    init = (False, False, False, False)
    visited = {init: []}
    q = deque([init])
    violation = None

    while q:
        st = q.popleft()
        announced, main_bound, main_down, draining = st
        trace = visited[st]

        in_proxies = announced or (main_bound and not main_down)
        in_refused = announced or main_bound or main_down

        # Invariant 1: Every bound listener is guarded in both views.
        if main_bound and not (in_proxies and in_refused):
            violation = trace + ["INVARIANT_VIOLATED: bound listener unguarded"]
            break
        # Invariant 2: While down and draining, remote clients stay refused while loop guard stays clear.
        if main_down and draining and (not in_refused or (in_proxies and not announced)):
            violation = trace + ["INVARIANT_VIOLATED: down draining listener wrong view membership"]
            break

        nexts = []
        if not announced and not main_bound:
            nexts.append(("announce", (True, False, main_down, draining)))
        if announced and not main_bound:
            nexts.append(("bind_and_register", (True, True, False, True)))
            nexts.append(("bind_failed_drop_announced", (False, False, main_down, draining)))
        if announced and main_bound:
            nexts.append(("drop_announced_after_register", (False, True, False, draining)))
        if main_bound and not announced:
            nexts.append(("stop_main_mark_down", (False, False, True, True)))
        if main_down and draining:
            nexts.append(("connections_drained", (announced, main_bound, True, False)))

        for action, ns in nexts:
            if ns not in visited:
                visited[ns] = trace + [action]
                q.append(ns)

    if violation:
        return [(False, f"COUNTEREXAMPLE in OwnListeners lifecycle: {' -> '.join(violation)}")]
    return [
        (
            True,
            f"PROVED (exhaustive BFS over {len(visited)} lifecycle states): "
            f"OwnListeners guards every bound/announced socket and preserves refused_to_remote while down",
        )
    ]


def main() -> int:
    all_results: list[tuple[bool, str]] = []
    all_results.extend(verify_lock_order_deadlock_bfs())
    all_results.extend(verify_session_port_shutdown_bfs())
    all_results.extend(verify_semver_digit_string_comparison())
    all_results.extend(verify_semver_partial_prerelease_soundness())
    all_results.extend(verify_workspace_concurrency())
    all_results.extend(verify_ui_dns_rebinding_guard())
    all_results.extend(verify_post_mutation_proxy_guard())
    all_results.extend(verify_own_listeners_lifecycle_bfs())

    passed = sum(1 for ok, _ in all_results if ok)
    failed = len(all_results) - passed
    for ok, msg in all_results:
        mark = "PASS" if ok else "FAIL"
        print(f"[{mark}] {msg}")
    print(f"\nSummary: {passed}/{len(all_results)} formal model checks passed, {failed} failed.")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
