#!/usr/bin/env python3
"""Checked CLI timings; build first with cargo build -j 4 --release --offline."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]


def executable(value):
    path = Path(shutil.which(str(value)) or value).resolve()
    if not path.is_file():
        raise argparse.ArgumentTypeError(f"Executable does not exist: {value}")
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--new", type=executable, default=ROOT / "target/release/new-nu-parser")
    parser.add_argument("--nu", type=executable, default=shutil.which("nu"))
    parser.add_argument("--matched-nu", type=executable)
    parser.add_argument("--baseline", type=executable, help="Preserved new-parser executable.")
    parser.add_argument("--output", type=Path, default=ROOT / "target/cli-benchmark")
    parser.add_argument("--samples", type=int, default=30)
    parser.add_argument("--warmups", type=int, default=5)
    args = parser.parse_args()
    if args.samples < 1 or args.warmups < 0 or not args.nu:
        parser.error("positive samples, nonnegative warmups and an existing Nu are required")
    commands = {"new": [str(executable(args.new)), "--run"],
                "nu": [str(executable(args.nu)), "-n", "--no-std-lib"]}
    if args.matched_nu:
        commands["nu_matched"] = [str(args.matched_nu), "-n", "--no-std-lib"]
    if args.baseline:
        commands["baseline"] = [str(args.baseline), "--run"]
    cases = {"startup": ("", b""), "closure_pipeline": (
        "1..10000 | each {|x| $x * 2} | math sum | print\n", b"100010000\n"),
        "custom_command_loop": (
            "def double [x: int] { $x * 2 }; mut total = 0; "
            "for i in 1..10000 { $total = $total + (double $i) }; print $total\n",
            b"100010000\n")}
    for count in (100_000, 1_000_000):
        cases[f"arithmetic_{count}"] = (
            f"mut total = 0; for i in 1..{count} {{ $total = $total + $i }}; print $total\n",
            f"{count * (count + 1) // 2}\n".encode())
    template = (ROOT / "benches/nu/def.nu").read_text()
    for count in (100, 500, 1000):
        cases[f"definitions_{count}"] = (
            "".join(template.replace("_BENCH_ITERATION", str(i)) for i in range(count))
            + '\nprint "ok"\n', b"ok\n")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    for name, (source, _) in cases.items():
        (output / f"{name}.nu").write_text(source)
    metadata = {"date": datetime.now(timezone.utc).isoformat(), "commands": commands,
                "samples": args.samples, "warmups": args.warmups, "seed": 20261227,
                "binary_sha256": {name: hashlib.sha256(Path(cmd[0]).read_bytes()).hexdigest()
                                  for name, cmd in commands.items()},
                "nushell": {name: json.loads(subprocess.check_output(
                    [*cmd, "-c", "version | to json"], cwd=ROOT, timeout=30))
                    for name, cmd in commands.items() if name.startswith("nu")}}
    tasks = [(name, engine) for name in cases for engine in commands]
    samples = {name: {engine: [] for engine in commands} for name in cases}
    rng = random.Random(metadata["seed"])
    for iteration in range(args.warmups + args.samples):
        rng.shuffle(tasks)
        for name, engine in tasks:
            started = time.perf_counter_ns()
            result = subprocess.run([*commands[engine], str(output / f"{name}.nu")],
                                    cwd=ROOT, capture_output=True, timeout=30)
            elapsed = (time.perf_counter_ns() - started) / 1_000_000
            if result.returncode or result.stdout != cases[name][1] or result.stderr:
                raise RuntimeError(f"{name}/{engine}: {result.returncode}, {result.stdout!r}, {result.stderr!r}")
            if iteration >= args.warmups:
                samples[name][engine].append(elapsed)
        if (iteration + 1) % 5 == 0 or iteration + 1 == args.warmups + args.samples:
            print(f"Finished {iteration + 1}/{args.warmups + args.samples} rounds", flush=True)
    medians = {name: {engine: statistics.median(values) for engine, values in engines.items()}
               for name, engines in samples.items()}
    (output / "results.json").write_text(json.dumps({"metadata": metadata,
        "median_ms": medians, "samples_ms": samples,
        "sources": {name: {"bytes": len(source.encode()), "sha256": hashlib.sha256(source.encode()).hexdigest()}
                    for name, (source, _) in cases.items()}}, indent=2) + "\n")
    report = ["# Checked CLI execution benchmark", "", f"Run: {metadata['date']}", "",
              f"{args.warmups} warmups and {args.samples} measured runs; serial randomized order.",
              "Wall time includes startup, compilation, execution and teardown. Exact stdout, empty stderr and success status are checked.",
              "Nu always uses `-n --no-std-lib`; all project builds use `-j 4`.",
              "Versions, build details and executable/source hashes are in `results.json`.", "",
              "| Workload | " + " | ".join(f"{e} median (ms)" for e in commands) + " |",
              "|---|" + "---:|" * len(commands)]
    for name, values in medians.items():
        report.append(f"| {name} | " + " | ".join(f"{values[e]:.3f}" for e in commands) + " |")
    text = "\n".join(report) + "\n"
    (output / "report.md").write_text(text)
    print(text, flush=True)


if __name__ == "__main__":
    main()
