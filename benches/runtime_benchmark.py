#!/usr/bin/env python3
"""Checked execution-only timings using Nu's timeit command inside each process."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import random
import statistics
import subprocess


ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--new", type=Path, default=ROOT / "target/release/new-nu-parser")
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--nu", type=Path, required=True)
    parser.add_argument("--output", type=Path, default=ROOT / "target/runtime-benchmark")
    parser.add_argument("--samples", type=int, default=30)
    parser.add_argument("--warmups", type=int, default=5)
    args = parser.parse_args()
    if args.samples < 1 or args.warmups < 0:
        parser.error("positive samples and nonnegative warmups are required")
    commands = {
        "new": [str(args.new.resolve()), "--run"],
        "before": [str(args.baseline.resolve()), "--run"],
        "nu_latest": [str(args.nu.resolve()), "-n", "--no-std-lib"],
    }
    for command in commands.values():
        if not Path(command[0]).is_file():
            parser.error(f"Executable does not exist: {command[0]}")
    cases = {}
    for count in (100_000, 1_000_000):
        cases[f"arithmetic_{count}"] = (
            f"mut total = 0; for i in 1..{count} {{ $total = $total + $i }}; $total",
            count * (count + 1) // 2,
        )
    for count in (10_000, 100_000):
        name = "custom_command_loop" if count == 10_000 else "custom_command_100000"
        cases[name] = (
            "def double [x: int] { $x * 2 }; mut total = 0; "
            f"for i in 1..{count} {{ $total = $total + (double $i) }}; $total",
            count * (count + 1),
        )
    cases["fresh_list_parameter"] = (
        "def add-one [xs: list] { $xs ++ [1] }; mut total = 0; "
        "for i in 1..300 { $total = $total + (add-one (seq 1 1000) | length) }; $total",
        300300,
    )
    cases["expression_heavy_20000"] = (
        "def compute [x: int] { "
        "($x + 1) + ($x + 2) + ($x + 3) + ($x + 4) + "
        "($x + 5) + ($x + 6) + ($x + 7) + ($x + 8) }; "
        "mut total = 0; for i in 1..20000 { $total = $total + (compute $i) }; $total",
        1600800000,
    )
    cases["list_accumulator_1500"] = (
        "def build [n: int] { mut xs = []; "
        "for i in 1..$n { $xs = $xs ++ [$i] }; $xs | length }; build 1500",
        1500,
    )
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    sources = {}
    for name, (source, _) in cases.items():
        source = "timeit --output { " + source + " } | to json --raw\n"
        (output / f"{name}.nu").write_text(source)
        sources[name] = hashlib.sha256(source.encode()).hexdigest()
    metadata = {
        "date": datetime.now(timezone.utc).isoformat(),
        "commands": commands, "samples": args.samples, "warmups": args.warmups,
        "seed": 20261227, "source_sha256": sources,
        "binary_sha256": {name: hashlib.sha256(Path(cmd[0]).read_bytes()).hexdigest()
                          for name, cmd in commands.items()},
        "nu_version": json.loads(subprocess.check_output(
            [*commands["nu_latest"], "-c", "version | to json"], cwd=ROOT, timeout=30)),
        "method": "timeit --output measures execution inside the process, excluding startup and compilation; serial randomized order",
    }
    samples = {name: {engine: [] for engine in commands} for name in cases}
    tasks = [(name, engine) for name in cases for engine in commands]
    rng = random.Random(metadata["seed"])
    for iteration in range(args.warmups + args.samples):
        rng.shuffle(tasks)
        for name, engine in tasks:
            result = subprocess.run(
                [*commands[engine], str(output / f"{name}.nu")],
                cwd=ROOT, capture_output=True, timeout=30,
            )
            if result.returncode or result.stderr:
                raise RuntimeError((name, engine, result.returncode, result.stderr))
            value = json.loads(result.stdout)
            if value["output"] != cases[name][1] or not isinstance(value["time"], int):
                raise RuntimeError((name, engine, value))
            if iteration >= args.warmups:
                samples[name][engine].append(value["time"])
        if (iteration + 1) % 5 == 0 or iteration + 1 == args.warmups + args.samples:
            print(f"Finished {iteration + 1}/{args.warmups + args.samples} rounds", flush=True)
    medians = {name: {engine: statistics.median(values) / 1_000_000
                      for engine, values in engines.items()}
               for name, engines in samples.items()}
    (output / "results.json").write_text(json.dumps({
        "metadata": metadata, "median_ms": medians, "samples_ns": samples,
    }, indent=2) + "\n")
    report = ["# Checked execution-only benchmark", "", metadata["method"] + ".",
              f"{args.warmups} warmups and {args.samples} measured runs; computed results and exit status checked.",
              "", "| Workload | new (ms) | before (ms) | latest Nu (ms) |",
              "|---|---:|---:|---:|"]
    for name, values in medians.items():
        report.append(f"| {name} | " + " | ".join(f"{values[e]:.3f}" for e in commands) + " |")
    text = "\n".join(report) + "\n"
    (output / "report.md").write_text(text)
    print(text, flush=True)


if __name__ == "__main__":
    main()
