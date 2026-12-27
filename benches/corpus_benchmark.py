#!/usr/bin/env python3
"""Measure compile/check compatibility first, then latency on mutually accepted files.

Example:
    cargo build -j 4 --release --offline --bin new-nu-parser
    python3 benches/corpus_benchmark.py

Sources are never evaluated as scripts. Nushell's nu-check may evaluate constant
expressions/attributes and resolve imports as part of its normal parse process.
"""
import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import random
import re
import shutil
import signal
import statistics
import subprocess
import time


ROOT = Path(__file__).resolve().parents[1]


def quote_nu(text):
    # Nu raw strings avoid shell interpretation and interpolation in file paths.
    fences = "#"
    while "'" + fences in text:
        fences += "#"
    return "r" + fences + "'" + text + "'" + fences


def run_process(command, cwd, timeout):
    started = time.perf_counter_ns()
    process = subprocess.Popen(
        command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        start_new_session=True,
    )
    try:
        stdout, stderr = process.communicate(timeout=timeout)
        timed_out = False
    except subprocess.TimeoutExpired:
        # Include descendants in cleanup if import/constant processing spawned any.
        os.killpg(process.pid, signal.SIGKILL)
        stdout, stderr = process.communicate()
        timed_out = True
    return {
        "elapsed_ms": (time.perf_counter_ns() - started) / 1_000_000,
        "returncode": process.returncode,
        "timed_out": timed_out,
        "stdout_bytes": len(stdout),
        "stderr_bytes": len(stderr),
        "stdout": stdout[:8192].decode("utf-8", errors="replace"),
        "stderr": stderr[:8192].decode("utf-8", errors="replace"),
    }


def classify(result, engine):
    if result["timed_out"]:
        return "timeout"
    if result["returncode"] not in (0, 1, 2):
        return "crash"
    if engine == "new":
        return "ok" if result["returncode"] == 0 else "rejected"
    if result["returncode"] == 0 and result["stdout"].strip() == "true":
        return "ok"
    return "rejected"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stdlib", type=Path, default=ROOT.parent / "nushell/crates/nu-std")
    parser.add_argument("--scripts", type=Path, default=ROOT.parent / "nu_scripts")
    parser.add_argument("--new", type=Path, default=ROOT / "target/release/new-nu-parser")
    parser.add_argument("--nu", default=shutil.which("nu"))
    parser.add_argument("--output", type=Path, default=ROOT / "target/corpus-benchmark")
    parser.add_argument("--baseline", type=Path, help="Previous results.json for acceptance and unchanged-file timing comparisons.")
    parser.add_argument("--samples", type=int, default=10)
    parser.add_argument("--warmups", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=2.0)
    parser.add_argument("--screen-only", action="store_true", help="Record compatibility without repeated latency measurements.")
    args = parser.parse_args()
    if args.samples < 1 or args.warmups < 0 or args.timeout <= 0:
        parser.error("samples/timeout must be positive and warmups nonnegative")
    args.output.mkdir(parents=True, exist_ok=True)
    if not args.nu:
        parser.error("Nushell was not found; supply --nu /path/to/nu")
    args.nu = str(Path(shutil.which(args.nu) or args.nu).resolve())
    stdlib = args.stdlib.resolve()
    corpora = {"stdlib": stdlib, "nu_scripts": args.scripts.resolve()}
    new_binary = args.new.resolve()
    if not new_binary.is_file() or not Path(args.nu).is_file():
        parser.error("Both --new and --nu must name existing executable files")
    (args.output / "progress.jsonl").write_text("")
    nu_prefix = [args.nu, "-n", "--no-std-lib", "-I", str(stdlib)]

    def command(engine, path, debug=False):
        if engine == "new":
            return [str(new_binary), "--no-print", "-I", str(stdlib), str(path)]
        check = "nu-check " + ("--debug " if debug else "") + quote_nu(str(path))
        return [*nu_prefix, "-c", check]

    records = []
    rng = random.Random(20261227)
    # Resolve existing std and std-rfc imports from source while startup loading
    # of the bundled standard library stays disabled.
    metadata = {
        "date": datetime.now(timezone.utc).isoformat(),
        "corpora": {name: str(path) for name, path in corpora.items()},
        "nu": json.loads(subprocess.check_output(
            [*nu_prefix, "-c", "version | to json"], text=True)),
        "new_binary": str(new_binary),
        "binary_sha256": {
            name: hashlib.sha256(Path(path).read_bytes()).hexdigest()
            for name, path in [("new", new_binary), ("nu", args.nu)]
        },
        "commands": {name: command(name, Path("FILE")) for name in ("new", "nu")},
        "warmups": args.warmups, "samples": args.samples,
        "screen_only": args.screen_only,
        "timeout_seconds": args.timeout,
        "seed": 20261227,
        "method": "one fresh process per file, serial randomized engine order; wall time includes startup, file reads, compilation/checking, diagnostics and teardown",
    }
    baseline = None
    if args.baseline:
        baseline = json.loads(args.baseline.read_text())
        metadata["baseline"] = str(args.baseline.resolve())
        metadata["baseline_binary_sha256"] = baseline["metadata"].get("binary_sha256", {})
    for label, directory in [("project", ROOT), ("nushell", stdlib), ("nu_scripts", corpora["nu_scripts"])]:
        revision = subprocess.run(["git", "-C", str(directory), "rev-parse", "HEAD"],
                                  capture_output=True, text=True)
        if revision.returncode == 0:
            metadata.setdefault("source_revisions", {})[label] = revision.stdout.strip()
    for name, root in corpora.items():
        files = sorted(root.rglob("*.nu"))
        for index, path in enumerate(files):
            record = {
                "corpus": name, "path": str(path),
                "relative_path": str(path.relative_to(root)),
                "bytes": path.stat().st_size,
                "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                "screening": {}, "samples_ms": {},
            }
            engines = ["new", "nu"]
            rng.shuffle(engines)
            for engine in engines:
                result = run_process(command(engine, path), root, args.timeout)
                result["status"] = classify(result, engine)
                result["stderr"] = re.sub(r"\x1b\[[0-9;]*m", "", result["stderr"])
                if engine == "new" and result["status"] == "rejected":
                    stage = re.search(r"\b(lex|parse|import|plugin|resolve|typecheck|codegen) error\b", result["stderr"])
                    result["failed_stage"] = stage.group(1) if stage else "other"
                record["screening"][engine] = result
            records.append(record)
            with (args.output / "progress.jsonl").open("a") as progress:
                progress.write(json.dumps(record) + "\n")
            if (index + 1) % 100 == 0 or index + 1 == len(files):
                counts = {engine: dict(Counter(r["screening"][engine]["status"]
                                              for r in records if r["corpus"] == name))
                          for engine in ("new", "nu")}
                print(f"Screened {name}: {index + 1}/{len(files)} {counts}", flush=True)
        (args.output / "screening.json").write_text(json.dumps(
            {"metadata": metadata, "files": records}, indent=2) + "\n")
    if args.screen_only:
        (args.output / "results.json").write_text(json.dumps(
            {"metadata": metadata, "files": records}, indent=2) + "\n")
        print(f"Compatibility screening saved to {args.output / 'results.json'}", flush=True)
        return
    common = [r for r in records if all(r["screening"][engine]["status"] == "ok"
                                      for engine in ("new", "nu"))]
    print(f"Mutually accepted files for repeat timings: {len(common)}", flush=True)
    tasks = [(record, engine) for record in common for engine in ("new", "nu")]
    for iteration in range(args.warmups + args.samples):
        rng.shuffle(tasks)
        for record, engine in tasks:
            path = Path(record["path"])
            result = run_process(command(engine, path), corpora[record["corpus"]], args.timeout)
            if classify(result, engine) != "ok":
                raise RuntimeError(f"Previously accepted file changed status: {path}, {engine}, {result}")
            if iteration >= args.warmups:
                record["samples_ms"].setdefault(engine, []).append(result["elapsed_ms"])
        if (iteration + 1) % 5 == 0 or iteration + 1 == args.warmups + args.samples:
            print(f"Repeated timings: {iteration + 1}/{args.warmups + args.samples}", flush=True)
    for record in common:
        record["median_ms"] = {engine: statistics.median(record["samples_ms"][engine])
                               for engine in ("new", "nu")}
        record["nu_over_new"] = record["median_ms"]["nu"] / record["median_ms"]["new"]
    # A few readable examples suffice; complete structured output is retained.
    for name, root in corpora.items():
        rejected = [r for r in records if r["corpus"] == name
                    and r["screening"]["nu"]["status"] == "rejected"][:3]
        for record in rejected:
            record["nu_debug"] = run_process(command("nu", Path(record["path"]), True), root, args.timeout)
    (args.output / "results.json").write_text(json.dumps(
        {"metadata": metadata, "files": records}, indent=2) + "\n")
    report = [
        "# Real-source corpus compilation benchmark", "",
        f"Run: {metadata['date']}", "",
        f"Reference Nushell: `{metadata['nu']['version']}` (`{metadata['nu'].get('build_rust_channel', 'unknown profile')}`). Project uses Nushell crates `0.118.1`.",
        "Release build: `cargo build -j 4 --release --offline --bin new-nu-parser`.", "",
        "Sources are checked/compiled individually, without running their script bodies.",
        "New parser: `new-nu-parser --no-print -I STDLIB_ROOT FILE` (lexer, parser, imports, resolver, typechecker and IR registration).",
        "Nushell: `nu -n --no-std-lib -I STDLIB_ROOT -c 'nu-check FILE'` (upstream parse/validation).",
        "The standard library's source directory is supplied for explicit imports; startup loading stays disabled.",
        "Constant expressions/attributes and imports can still be processed during checking.", "",
        f"Every .nu file recursively discovered in both corpora was screened, with a {args.timeout:g}s timeout per process.",
        "Rejected files, crashes and timeouts are counted separately. They are excluded from speed comparisons.",
        f"Mutually accepted files get {args.warmups} warmups and {args.samples} measured runs per engine.",
        "Execution is serial with randomized file/engine order. Timings include process startup and teardown.", "",
        "| Corpus | Files | Source bytes | New OK | New rejected | New crash | New timeout | Nu OK | Nu rejected | Nu crash | Nu timeout | Both OK |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for name in corpora:
        group = [r for r in records if r["corpus"] == name]
        counts = {engine: Counter(r["screening"][engine]["status"] for r in group)
                  for engine in ("new", "nu")}
        common_group = [r for r in common if r["corpus"] == name]
        report.append(f"| {name} | {len(group)} | {sum(r['bytes'] for r in group):,} | "
                      + " | ".join(str(counts[e][s]) for e in ("new", "nu")
                                   for s in ("ok", "rejected", "crash", "timeout"))
                      + f" | {len(common_group)} |")
    report += ["", "## Acceptance differences", "",
               "Reference-only acceptance identifies remaining compatibility gaps. New-only acceptance also needs investigation; it can reflect missing validation or a reference version/feature difference.", "",
               "| Corpus | Reference accepted / new rejected | New accepted / reference rejected |",
               "|---|---:|---:|"]
    for name in corpora:
        group = [r for r in records if r["corpus"] == name]
        reference_only = sum(r["screening"]["nu"]["status"] == "ok"
                             and r["screening"]["new"]["status"] != "ok" for r in group)
        new_only = sum(r["screening"]["new"]["status"] == "ok"
                       and r["screening"]["nu"]["status"] != "ok" for r in group)
        report.append(f"| {name} | {reference_only} | {new_only} |")
    report += ["", "## Comparable successful-file timings", "",
               "Totals below sum each file's median; both engines use exactly the same files.", "",
               "| Corpus | Files | Bytes | New total (ms) | Nu total (ms) | Nu / new |",
               "|---|---:|---:|---:|---:|---:|"]
    for name in corpora:
        group = [r for r in common if r["corpus"] == name]
        if not group:
            report.append(f"| {name} | 0 | 0 | — | — | — |")
            continue
        new_ms = sum(r["median_ms"]["new"] for r in group)
        nu_ms = sum(r["median_ms"]["nu"] for r in group)
        report.append(f"| {name} | {len(group)} | {sum(r['bytes'] for r in group):,} | {new_ms:.3f} | {nu_ms:.3f} | {nu_ms/new_ms:.2f}x |")
    report += ["", "## Largest mutually accepted files", "",
               "| Corpus / relative file | Bytes | New median (ms) | Nu median (ms) | Nu / new |",
               "|---|---:|---:|---:|---:|"]
    for r in sorted(common, key=lambda r: r["bytes"], reverse=True)[:12]:
        report.append(f"| {r['corpus']}/{r['relative_path']} | {r['bytes']:,} | {r['median_ms']['new']:.3f} | {r['median_ms']['nu']:.3f} | {r['nu_over_new']:.2f}x |")
    if baseline:
        previous = {(r["corpus"], r["relative_path"]): r for r in baseline["files"]}
        report += ["", "## Changes from preserved baseline", "",
                   "Acceptance changes count unchanged source files. Timing changes use the same unchanged files accepted and measured in both runs.", "",
                   "The amount of checking may differ: newer builds can load dependencies or validate semantics that older builds ignored. Equal source hashes alone do not prove equal compiler work.", "",
                   "| Corpus | Newly accepted | Newly rejected | Timed files | Before new total (ms) | Current new total (ms) | Before / current |",
                   "|---|---:|---:|---:|---:|---:|---:|"]
        comparisons = {}
        for name in corpora:
            pairs = [(previous.get((r["corpus"], r["relative_path"])), r)
                     for r in records if r["corpus"] == name]
            pairs = [(old, new) for old, new in pairs
                     if old and old["sha256"] == new["sha256"]]
            gains = sum(old["screening"]["new"]["status"] != "ok"
                        and new["screening"]["new"]["status"] == "ok" for old, new in pairs)
            losses = sum(old["screening"]["new"]["status"] == "ok"
                         and new["screening"]["new"]["status"] != "ok" for old, new in pairs)
            timed = [(old, new) for old, new in pairs
                     if old.get("median_ms", {}).get("new") and new.get("median_ms", {}).get("new")]
            before = sum(old["median_ms"]["new"] for old, _ in timed)
            after = sum(new["median_ms"]["new"] for _, new in timed)
            comparisons[name] = {"newly_accepted": gains, "newly_rejected": losses,
                                 "timed_files": len(timed), "before_new_ms": before, "current_new_ms": after}
            values = f"{before:.3f} | {after:.3f} | {before/after:.2f}x" if timed else "— | — | —"
            report.append(f"| {name} | {gains} | {losses} | {len(timed)} | {values} |")
        (args.output / "baseline-comparison.json").write_text(json.dumps(comparisons, indent=2) + "\n")
    report += ["", "## Example failures", ""]
    for name in corpora:
        for engine in ("new", "nu"):
            for status in ("crash", "timeout", "rejected"):
                examples = [r for r in records if r["corpus"] == name
                            and r["screening"][engine]["status"] == status][:3]
                for r in examples:
                    result = r.get("nu_debug", r["screening"][engine]) if engine == "nu" else r["screening"][engine]
                    detail = (result["stderr"] or result["stdout"]).strip().splitlines()
                    detail = " ".join(detail[:4])[:240]
                    report.append(f"- {name}, {engine}, {status}: `{r['relative_path']}` — {detail or 'deadline exceeded'}")
    report += ["", "## Interpretation", "",
               "This is a compatibility-limited CLI compile/check comparison, not a runtime benchmark or a pure parser comparison.",
               "The new compiler performs additional IR registration and supports less syntax. Check metadata for reference version, build profile and enabled commands before comparing timings.",
               "A successful exit is not proof of equivalent semantic coverage. Imports are loaded by the local frontend, but runtime behavior is not exercised and accepted files can have deferred external-command lookups.",
               "Source imports, parser-time metadata handling and missing dependencies can affect acceptance and timing.",
               "Files rejected by either engine cannot establish successful-compilation speed. Small accepted files mostly measure process startup.",
               "Raw samples, diagnostic excerpts, executable/source hashes and all per-file outcomes are in `results.json`."]
    text = "\n".join(report) + "\n"
    (args.output / "report.md").write_text(text)
    print(text, flush=True)


if __name__ == "__main__":
    main()
