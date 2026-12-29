#!/usr/bin/env python3
"""Run a real kb-baseline with the local Claude Code (`claude -p`) as the reviewer.

usage: claude-review.py PREPARED_DIR RUNS_DIR [--raw DIR] [--work DIR] [--case ID]... [--setup SETUP]

PREPARED_DIR is the output of `kb-baseline prepare` (`make baseline-prepare OUT=<dir>`). For each
<case>/<setup> in it, the script copies the prepared files to an isolated folder outside this
repository, runs `claude -p` there with read-only tools and no user settings, and writes
RUNS_DIR/<case>/<setup>.json from run.template.json, the reviewer's answer and the measured latency,
tokens and cost. The model comes from the case's frozen fields in input.json. Claude Code's raw
output is kept in the --raw directory (default: RUNS_DIR with ".raw" appended), never in RUNS_DIR.
A run whose output file already exists is skipped, so a stopped baseline can be resumed.

It uses the Claude Code login of whoever runs it and costs money. It is not part of `make check`,
not a CI job, and no test runs it. Standard library only.
"""

import argparse
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

# The reviewer prompt below is the guideline. Change the prompt only together with this version and
# the `guideline_version` frozen in every case.json, before any run.
GUIDELINE_VERSION = "guideline-2026-01"
SETUPS = ("local", "kb")
OUTPUT_KEYS = ("findings", "withdrawn", "open_questions", "gaps", "outward_draft")
TIMEOUT_S = 900
REPO_ROOT = Path(__file__).resolve().parents[3]

SYSTEM = """You are a code reviewer. You review one change in a small repository and report \
only real problems the change introduces, each anchored to a line. Work only from the files in \
the current folder: `diff.patch` (the change from base to head), `repo/` (the repository at \
head, a Git checkout you can read but not run commands in) and `input.json` (the change's \
steps and, when present, records from a knowledge base that you may use as evidence).

Answer with ONE JSON object and nothing else (no prose, no code fence), with exactly these keys:

{
  "findings": [ {"severity": "P0|P1|P2", "title": "...", "anchor": ANCHOR, "citations": [CITATION, ...]} ],
  "withdrawn": [ {"concern": "...", "anchor": ANCHOR, "reason": "...", "citations": [CITATION, ...]} ],
  "open_questions": ["..."],
  "gaps": [],
  "outward_draft": "..."
}

ANCHOR = {"path": "<file path relative to the repository root>", "rev": "step:<step name>", "line": <1-based line>}
  Use the step names from input.json `steps` (for example step:head). A line that the change \
deleted is anchored at the base step.
  `line` is a line number of the file itself at that step, never a line number of diff.patch. \
For the head step, read the file under repo/ and count its lines. For a line that exists only at \
the base step, count from the old-file start in the hunk header (`@@ -<start>,...`) of diff.patch.
CITATION = {"kind": "code", "rev": "step:<step name>", "path": "...", "line": <n>}
        or {"kind": "evidence", "evidence_id": "<id from input.json evidence>", "locator": "<its locator>"}
  A code citation's `line` follows the same rule as an anchor's.

Rules:
- A finding is a problem this change introduces that the author should fix. Do not report \
style, naming or hypothetical issues. If the change is fine, return no findings.
- Cite only code that exists at the cited step and only evidence listed in input.json. Never \
invent ids, steps or lines.
- `withdrawn`: a concern you considered and then dropped because some code or evidence shows \
it is handled; cite what shows it.
- `gaps`: list "excerpt_withheld" when some evidence in input.json has `excerpt_withheld` \
true; otherwise leave it empty.
- `outward_draft`: a short message to the change's author. It may use the code and only the \
evidence whose `outward_ok` is true; never mention evidence with `outward_ok` false.
"""

PROMPT = "Review the change in this folder and answer with the JSON object described."

# Read-only tools, no MCP servers, no user or local settings, no saved session.
ALLOWED_TOOLS = "Read Grep Glob"
DISALLOWED_TOOLS = "Bash Edit Write NotebookEdit WebFetch WebSearch Task"


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Run a kb-baseline with Claude Code as the reviewer.")
    parser.add_argument("prepared", type=Path, help="output directory of `kb-baseline prepare`")
    parser.add_argument("runs", type=Path, help="where to write <case>/<setup>.json")
    parser.add_argument("--raw", type=Path, help="where to keep Claude Code's raw output")
    parser.add_argument("--work", type=Path, help="parent of the isolated folders (default: a new temporary directory)")
    parser.add_argument("--case", action="append", default=[], help="only this case (repeatable)")
    parser.add_argument("--setup", choices=SETUPS, help="only this setup")
    return parser.parse_args(argv)


def inside(path: Path, parent: Path) -> bool:
    return path == parent or parent in path.parents


def check_places(prepared: Path, runs: Path, raw: Path, work: Path) -> None:
    """Refuses directories that would mix runs, raw output and reviewer input, or touch the repo."""
    if not (prepared / ".kb-baseline-prepare.lock").exists() and not any(prepared.glob("*/*/input.json")):
        sys.exit(f"{prepared} does not look like the output of `kb-baseline prepare`")
    for name, path in (("RUNS_DIR", runs), ("--raw", raw), ("--work", work)):
        if inside(path, REPO_ROOT):
            sys.exit(f"{name} must be outside the repository ({REPO_ROOT})")
        if inside(path, prepared) or inside(prepared, path):
            sys.exit(f"{name} must not overlap PREPARED_DIR")
    for a_name, a, b_name, b in (("RUNS_DIR", runs, "--raw", raw), ("RUNS_DIR", runs, "--work", work),
                                 ("--raw", raw, "--work", work)):
        if inside(a, b) or inside(b, a):
            sys.exit(f"{a_name} and {b_name} must not overlap")


def extract_json(text: str) -> dict:
    text = text.strip()
    if text.startswith("```"):
        text = text.split("\n", 1)[-1].rsplit("```", 1)[0]
    start, end = text.find("{"), text.rfind("}")
    if start < 0 or end < start:
        raise ValueError("no JSON object in the answer")
    answer = json.loads(text[start : end + 1])
    if not isinstance(answer, dict):
        raise ValueError("the answer is not a JSON object")
    return answer


def answer_fields(answer: dict) -> dict:
    fields = {}
    for key in OUTPUT_KEYS:
        empty = "" if key == "outward_draft" else []
        value = answer.get(key, empty)
        if not isinstance(value, type(empty)):
            raise ValueError(f"`{key}` has the wrong type")
        fields[key] = value
    return fields


def claude_command(model: str) -> list[str]:
    return [
        "claude", "-p", PROMPT,
        "--model", model,
        "--setting-sources", "project",
        "--strict-mcp-config",
        "--system-prompt", SYSTEM,
        "--allowedTools", ALLOWED_TOOLS,
        "--disallowedTools", DISALLOWED_TOOLS,
        "--no-session-persistence",
        "--output-format", "json",
    ]


def review(source: Path, work: Path, raw_file: Path, out_file: Path) -> str:
    """Runs one review and writes its run file. Returns a one-line summary."""
    if work.exists():
        shutil.rmtree(work)
    # Only the prepared files: repo/, diff.patch and input.json. The template is run metadata.
    shutil.copytree(source, work, symlinks=True)
    template = json.loads((work / "run.template.json").read_text(encoding="utf-8"))
    (work / "run.template.json").unlink()
    frozen = json.loads((work / "input.json").read_text(encoding="utf-8"))["frozen"]
    if frozen != template["frozen"]:
        raise ValueError("input.json and run.template.json disagree on the frozen fields")
    if frozen["guideline_version"] != GUIDELINE_VERSION:
        raise ValueError(f"the case freezes {frozen['guideline_version']}, this prompt is {GUIDELINE_VERSION}")

    started = time.monotonic()
    done = subprocess.run(claude_command(frozen["model"]), cwd=work, capture_output=True, text=True,
                          timeout=TIMEOUT_S, check=False)
    wall_ms = int((time.monotonic() - started) * 1000)
    raw_file.parent.mkdir(parents=True, exist_ok=True)
    raw_file.write_text(done.stdout, encoding="utf-8")
    if done.returncode != 0:
        raise RuntimeError(f"claude exited {done.returncode}: {done.stderr[-500:]}")
    meta = json.loads(done.stdout)
    fields = answer_fields(extract_json(meta.get("result") or ""))
    usage = meta.get("usage") or {}
    tokens = sum(int(usage.get(key) or 0) for key in (
        "input_tokens", "output_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"))

    run = {**template, **fields}
    run["measurements"] = {
        "latency_ms": int(meta.get("duration_ms") or wall_ms),
        "tokens": tokens,
        "cost_usd": float(meta.get("total_cost_usd") or 0.0),
    }
    out_file.parent.mkdir(parents=True, exist_ok=True)
    out_file.write_text(json.dumps(run, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    m = run["measurements"]
    return (f"{len(fields['findings'])} findings, {len(fields['withdrawn'])} withdrawn, "
            f"{m['latency_ms']} ms, {m['tokens']} tokens, ${m['cost_usd']:.4f}")


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    prepared = args.prepared.resolve()
    runs = args.runs.resolve()
    raw = (args.raw or args.runs.with_name(args.runs.name + ".raw")).resolve()
    work = (args.work or Path(tempfile.mkdtemp(prefix="kb-baseline-claude-"))).resolve()
    check_places(prepared, runs, raw, work)
    if shutil.which("claude") is None:
        sys.exit("`claude` (Claude Code) is not on PATH")

    cases = sorted(p.name for p in prepared.iterdir() if p.is_dir())
    if args.case:
        unknown = sorted(set(args.case) - set(cases))
        if unknown:
            sys.exit(f"not in PREPARED_DIR: {', '.join(unknown)}")
        cases = [c for c in cases if c in args.case]
    setups = [args.setup] if args.setup else list(SETUPS)

    failed = 0
    for case in cases:
        for setup in setups:
            source = prepared / case / setup
            out_file = runs / case / f"{setup}.json"
            if not source.is_dir():
                continue
            if out_file.exists():
                print(f"{case}/{setup}: skipped, {out_file} exists")
                continue
            try:
                summary = review(source, work / f"{case}-{setup}", raw / case / f"{setup}.json", out_file)
            except (OSError, ValueError, KeyError, RuntimeError, subprocess.TimeoutExpired) as err:
                failed += 1
                print(f"{case}/{setup}: failed: {err}", file=sys.stderr)
                continue
            print(f"{case}/{setup}: {summary}")
    print(f"work: {work}\nraw: {raw}\nruns: {runs}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
