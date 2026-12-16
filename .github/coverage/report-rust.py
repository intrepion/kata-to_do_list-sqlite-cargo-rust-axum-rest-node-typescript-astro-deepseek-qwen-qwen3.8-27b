"""Measure production Rust via the real integration test, without test-only code in scope."""
import http.client
import json
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time
import os

toolchain = "+nightly-2026-11-26"
root = Path.cwd().resolve()
sources = set((root / "src").rglob("*.rs"))
if not sources or not (root / "Cargo.toml").is_file():
    raise SystemExit("Run this helper from server/")

def capture(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs)

def smoke_server(executable, work, env, *, release):
    # Reserve an ephemeral loopback port immediately before the child binds.
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    addr = f"127.0.0.1:{port}"
    mode = "release" if release else "debug"
    log_path = work / f"server-{mode}.log"
    fixture = root / "tests/fixtures/index.html"
    with log_path.open("w") as log, subprocess.Popen(
        [executable, "--addr", addr, "--db", f"smoke-{mode}.sqlite", "--web-index", fixture],
        cwd=work, stdout=log, stderr=subprocess.STDOUT, env=env,
    ) as process:
        try:
            deadline = time.monotonic() + 10
            while f"listening on http://{addr}/api/todos" not in log_path.read_text():
                if process.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("Instrumented server failed to listen: " + log_path.read_text())
                time.sleep(0.025)
            connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                connection.request("GET", "/browser-route")
                reply = connection.getresponse()
                page = reply.read()
                if release:
                    if reply.status != 404 or json.loads(page)["error"]["code"] != "not_found":
                        raise RuntimeError("Release executable did not return a JSON 404")
                elif reply.status != 200 or b"Local coverage fixture" not in page:
                    raise RuntimeError("Debug executable did not serve the localhost fixture")
                connection.request("POST", "/api/todos", json.dumps({"title": "Binary smoke"}),
                                   {"Content-Type": "application/json"})
                reply = connection.getresponse()
                todo = json.loads(reply.read())
                if reply.status != 201 or todo["title"] != "Binary smoke":
                    raise RuntimeError("Could not create a todo in the real server")
                connection.request("GET", f"/api/todos/{todo['id']}")
                reply = connection.getresponse()
                if reply.status != 200 or json.loads(reply.read()) != todo:
                    raise RuntimeError("Created todo did not round-trip through loopback HTTP")
            finally:
                connection.close()
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)
    print(f"{mode} executable smoke passed: real server and SQLite over ephemeral loopback HTTP")


with tempfile.TemporaryDirectory(prefix="qwen-rust-coverage-") as scratch:
    work = Path(scratch)
    env = dict(os.environ, CARGO_TARGET_DIR=str(work / "target"),
               RUSTFLAGS="-C instrument-coverage -Z coverage-options=branch -C llvm-args=-runtime-counter-relocation",
               LLVM_PROFILE_FILE=str(work / "build-%p-%m.profraw"))
    build = capture("cargo", toolchain, "test", "--test", "router_build_repair",
                    "--no-run", "--message-format=json", env=env)
    artifacts = [json.loads(line) for line in build.splitlines()]
    tests = [r for r in artifacts if r.get("reason") == "compiler-artifact"
             and r.get("executable") and r["target"]["name"] == "router_build_repair"]
    if len(tests) != 1:
        raise SystemExit("Expected one exact integration test binary")
    exe = tests[0]["executable"]
    subprocess.run([exe], check=True, env=dict(env, LLVM_PROFILE_FILE=str(work / "coverage-%p-%m.profraw")))
    objects = sorted({r["executable"] for r in artifacts if r.get("executable")
                      and r.get("reason") == "compiler-artifact"
                      and Path(r["target"]["src_path"]).resolve() == root / "src/main.rs"
                      and not r["profile"]["test"]})
    if len(objects) != 1:
        raise SystemExit("Expected one exact server binary")
    # Live request counters are written before termination (the server has no shutdown hook).
    live_env = dict(env, LLVM_PROFILE_FILE=str(work / "coverage-%p-%m%c.profraw"))
    smoke_server(objects[0], work, live_env, release=False)

    # Release mode has a different coverage map. Verify its behavior independently
    # rather than merging incompatible debug/release counters.
    release_env = dict(os.environ, CARGO_TARGET_DIR=str(work / "target"))
    release_env.pop("LLVM_PROFILE_FILE", None)
    release_env.pop("RUSTFLAGS", None)
    release_build = capture("cargo", toolchain, "build", "--release", "--bin", "todo-server",
                            "--message-format=json", env=release_env)
    release_objects = {r["executable"] for r in map(json.loads, release_build.splitlines())
                       if r.get("reason") == "compiler-artifact" and r.get("executable")
                       and r["target"]["name"] == "todo-server"}
    if len(release_objects) != 1:
        raise SystemExit("Expected one exact release server binary")
    release = release_objects.pop()
    smoke_server(release, work, release_env, release=True)
    profiles = sorted(str(p) for p in work.glob("coverage-*.profraw"))
    if not profiles:
        raise SystemExit("No profiles were generated")
    host = next(line.split(": ", 1)[1] for line in capture("rustc", toolchain, "-vV")
                .splitlines() if line.startswith("host: "))
    tools = Path(capture("rustc", toolchain, "--print", "sysroot").strip()) / "lib/rustlib" / host / "bin"
    profile = work / "coverage.profdata"
    subprocess.run([tools/"llvm-profdata", "merge", "-sparse", *profiles, "-o", profile], check=True)
    report = json.loads(capture(tools/"llvm-cov", "export", "-summary-only",
                                f"-instr-profile={profile}", exe,
                                *(f"-object={p}" for p in objects)))
    rows = {}
    for data in report["data"]:
        for entry in data["files"]:
            path = Path(entry["filename"]).resolve()
            if path in sources:
                if path in rows:
                    raise SystemExit(f"Duplicate coverage summary for {path.relative_to(root)}")
                rows[path] = entry["summary"]
    counts = {k: [0, 0] for k in ["lines", "branches"]}
    for path in sorted(sources):
        row = rows.get(path)
        if row is None:
            print(path.relative_to(root), "unmapped: not omitted from authored scope")
            continue
        for category in counts:
            counts[category][0] += row[category]["covered"]
            counts[category][1] += row[category]["count"]
        print(path.relative_to(root), {k: (row[k]["covered"], row[k]["count"]) for k in counts})
    display = capture(tools/"llvm-cov", "show", "-show-branches=count",
                      f"-instr-profile={profile}", exe,
                      *(f"-object={p}" for p in objects),
                      *(str(p) for p in sorted(rows)))
    current_file = ""
    previous_line = ""
    for line in display.splitlines():
        if line.endswith(".rs:"):
            current_file = line
        elif re.search(r"Branch \(", line) and re.search(r"\b(?:True|False): 0\b", line):
            print("UNCOVERED BRANCH", current_file, line.strip())
        elif re.match(r"^\s*\d+\|", line):
            previous_line = line
            if re.match(r"^\s*\d+\|\s*0\|", line):
                print("UNCOVERED LINE", current_file, previous_line.strip())
    print("MEASURED TOTAL:", counts)
    complete = sources == rows.keys() and counts["branches"][1] > 0
    print("Authored scope:", "complete" if complete else "incomplete; no repository tally credit")
