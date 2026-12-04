"""Measure production Rust via the real integration test, without test-only code in scope."""
import json
from pathlib import Path
import re
import subprocess
import tempfile
import os

toolchain = "+nightly-2026-11-26"
root = Path.cwd().resolve()
sources = set((root / "src").rglob("*.rs"))
if not sources or not (root / "Cargo.toml").is_file():
    raise SystemExit("Run this helper from server/")

def capture(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs)

with tempfile.TemporaryDirectory(prefix="qwen-rust-coverage-") as scratch:
    work = Path(scratch)
    env = dict(os.environ, CARGO_TARGET_DIR=str(work / "target"),
               RUSTFLAGS="-C instrument-coverage -Z coverage-options=branch",
               LLVM_PROFILE_FILE=str(work / "coverage-%p-%m.profraw"))
    build = capture("cargo", toolchain, "test", "--test", "router_build_repair",
                    "--no-run", "--message-format=json", env=env)
    artifacts = [json.loads(line) for line in build.splitlines()]
    tests = [r for r in artifacts if r.get("reason") == "compiler-artifact"
             and r.get("executable") and r["target"]["name"] == "router_build_repair"]
    if len(tests) != 1:
        raise SystemExit("Expected one exact integration test binary")
    exe = tests[0]["executable"]
    subprocess.run([exe], check=True, env=env)
    objects = sorted({r["executable"] for r in artifacts if r.get("executable")
                      and r.get("reason") == "compiler-artifact"
                      and Path(r["target"]["src_path"]).resolve() == root / "src/main.rs"
                      and not r["profile"]["test"]})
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
