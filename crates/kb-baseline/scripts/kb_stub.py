"""Loopback knowledge base stub for `claude-review.py --reviewer rcr --setup kb` (#63).

The stub answers `POST /v1/query` on 127.0.0.1 from the prepared evidence of one case (input.json), in
the `query-response/v1` shape that repo-context-review's `kb-check` accepts. `kb_session` writes a
private config and token file for one run, starts the stub and puts the transport script beside the
repo-context-review test build (`cargo build --features test-kb-config`, which reads the config from
`RCR_TEST_KB_CONFIG`). Synthetic data only. Standard library only, Python 3.9 or newer.
"""

from __future__ import annotations

import contextlib
import hashlib
import hmac
import json
import os
import re
import secrets
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

CONFIG_VAR = "RCR_TEST_KB_CONFIG"
TEST_BUILD_MARKER = "test-only build"
ORG, PROVIDER_INSTANCE = "baseline-org", "scm.example.invalid"
AUDIENCE_INTERNAL, AUDIENCE_OUTWARD = "self", "outward-readers"
MODEL = {"provider": "claude-code", "region": "local"}
MAX_REQUEST_BYTES = 256 * 1024
SHA = re.compile(r"^[0-9a-f]{40}$")
# One body for every refusal that is not a bad request, so a missing repository, a repository the
# token may not read and an audience nobody holds cannot be told apart.
NOT_FOUND = {"schema": "error/v1", "error": {"code": "not_found", "message": "Not found."}}


def evidence_id(original: str) -> str:
    """`evidence/v1` wants `ev-` and 64 hex digits; the case's ids are readable names, so they are hashed."""
    return "ev-" + hashlib.sha256(original.encode("utf-8")).hexdigest()


def id_map(prepared: dict) -> dict[str, str]:
    """Hashed id to the case's own id, for mapping the reviewer's citations back."""
    return {evidence_id(r["evidence_id"]): r["evidence_id"] for r in prepared["evidence"]}


def without_locator(prepared: dict) -> frozenset:
    """Hashed ids of records without a locator: the stub serves a made-up one for them."""
    return frozenset(evidence_id(r["evidence_id"]) for r in prepared["evidence"] if not r.get("locator"))


def digest(text: str) -> str:
    return "sha256:" + hashlib.sha256(text.encode("utf-8")).hexdigest()


def item_for(record: dict, as_of: str, repo: dict) -> dict:
    """One `query-response/v1` item. Every time is the case's as_of: the prepared file carries no other."""
    original = record["evidence_id"]
    evidence = {
        "schema": "evidence/v1",
        "evidence_id": evidence_id(original),
        "scope": {"tenant": "baseline-tenant", **repo},
        "binding": "baseline",
        "source": {"provider": "tracker", "instance": "tracker.example.invalid"},
        "object": {"type": "document", "native_id": original, "revision": "1"},
        "locator": record.get("locator") or f"https://tracker.example.invalid/evidence/{original}",
        "content_digest": digest(original + "\n" + record.get("excerpt", "")),
        "retrieved_at": as_of,
        "event_time": as_of,
        "recorded_at": as_of,
        "valid_from": as_of,
        "sensitivity": "public" if record["outward_ok"] else "internal",
        "acl_version": "baseline-1",
        "acl_checked_at": as_of,
        "policy_epoch": 1,
        "retention": {"policy": "baseline"},
    }
    item = {"evidence": evidence, "reason": "text_match"}
    if record["excerpt_withheld"]:
        item["excerpt_withheld"] = "permission"
    elif record.get("excerpt"):
        item["excerpt"] = record["excerpt"]
    return item


def answer_for(prepared: dict, revision: str, outward: bool, repo: dict) -> dict:
    """The answer for one audience: the outward one holds only what the outward draft may use."""
    records = [r for r in prepared["evidence"] if r["outward_ok"] or not outward]
    withheld = any(r["excerpt_withheld"] for r in records)
    return {
        "schema": "query-response/v1",
        "snapshot": None if prepared["snapshot"] is None else {"generation": 1},
        "revision": revision,
        "complete": not withheld,
        "gaps": ["excerpt_withheld"] if withheld else [],
        "items": [item_for(r, prepared["as_of"], repo) for r in records],
    }


class KbStub:
    """Serves one case's prepared evidence on 127.0.0.1 and an ephemeral port until closed."""

    def __init__(self, prepared: dict, token: str, repo: dict):
        stub = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args) -> None:
                pass

            def do_POST(self) -> None:
                stub.handle(self)

        self.prepared, self.token, self.repo = prepared, token, repo
        self.requests: list[dict] = []
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.endpoint = f"http://127.0.0.1:{self.server.server_address[1]}"

    def __enter__(self) -> "KbStub":
        self.thread.start()
        return self

    def __exit__(self, *_exc) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=10)

    def send(self, handler, status: int, body: dict) -> None:
        data = json.dumps(body).encode("utf-8")
        handler.send_response(status)
        handler.send_header("Content-Type", "application/json")
        handler.send_header("Content-Length", str(len(data)))
        handler.end_headers()
        handler.wfile.write(data)

    def error(self, handler, status: int, code: str) -> None:
        self.send(handler, status, {"schema": "error/v1", "error": {"code": code, "message": "Refused."}})

    def handle(self, handler) -> None:
        try:
            length = int(handler.headers.get("Content-Length") or 0)
        except ValueError:
            return self.error(handler, 400, "bad_request")
        raw = handler.rfile.read(length) if 0 <= length <= MAX_REQUEST_BYTES else b""
        sent = handler.headers.get("Authorization", "")
        if not hmac.compare_digest(sent.encode("utf-8"), f"Bearer {self.token}".encode("utf-8")):
            return self.send(handler, 401, NOT_FOUND)
        if handler.path != "/v1/query":
            return self.send(handler, 404, NOT_FOUND)
        try:
            body = json.loads(raw)
        except ValueError:
            body = None
        if not isinstance(body, dict):
            return self.error(handler, 400, "bad_request")
        if body.get("schema") != "query-request/v1":
            return self.error(handler, 400, "unsupported_schema_version")
        revision = body.get("revision")
        if not isinstance(revision, str) or not SHA.match(revision):
            return self.error(handler, 400, "bad_request")
        audience = body.get("audience")
        if body.get("repo") != self.repo or audience not in (AUDIENCE_INTERNAL, AUDIENCE_OUTWARD):
            return self.send(handler, 404, NOT_FOUND)
        self.requests.append({"audience": audience, "revision": revision})
        self.send(handler, 200, answer_for(self.prepared, revision, audience == AUDIENCE_OUTWARD, self.repo))


REVISION = "a" * 40
PREPARED = {
    "as_of": "2026-01-05T00:00:00Z",
    "snapshot": "snap-x-1",
    "evidence": [
        {"evidence_id": "ev-adr-11", "locator": "https://tracker.example.invalid/issues/adr-11", "title": "t",
         "excerpt": "Public text.", "outward_ok": True, "excerpt_withheld": False},
        {"evidence_id": "ev-adr-12", "excerpt": "Internal text.", "outward_ok": False, "excerpt_withheld": False},
        {"evidence_id": "ev-adr-13", "outward_ok": False, "excerpt_withheld": True},
    ],
}


def post_bytes(endpoint: str, token, body, path: str = "/v1/query", raw: bytes | None = None):
    """(status, body bytes) of one POST; token None sends no Authorization header."""
    headers = {"Content-Type": "application/json"}
    if token is not None:
        headers["Authorization"] = f"Bearer {token}"
    data = raw if raw is not None else json.dumps(body).encode()
    request = urllib.request.Request(endpoint + path, data=data, headers=headers, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=10) as answer:
            return answer.status, answer.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()


def post(endpoint: str, token, body, path: str = "/v1/query", raw: bytes | None = None):
    """(status, parsed body) of one POST."""
    status, data = post_bytes(endpoint, token, body, path, raw)
    return status, json.loads(data or b"null")


def query(audience: str = "self", **changes) -> dict:
    body = {"schema": "query-request/v1", "revision": REVISION, "purpose": "review", "audience": audience,
            "repo": REPO_FOR_TEST, "recipients": [{"type": "model", "provider": "p", "region": "r"}]}
    return {**body, **changes}


REPO_FOR_TEST = {"org": "baseline-org", "provider_instance": "scm.example.invalid", "repository": "case-a"}


def self_test_stub() -> None:
    token = "tok-0123456789abcdef"
    with KbStub(PREPARED, token, REPO_FOR_TEST) as stub:
        assert stub.endpoint.startswith("http://127.0.0.1:"), stub.endpoint
        status, answer = post(stub.endpoint, token, query())
        assert status == 200 and answer["schema"] == "query-response/v1" and answer["revision"] == REVISION, answer
        assert answer["snapshot"] == {"generation": 1} and answer["complete"] is False
        assert answer["gaps"] == ["excerpt_withheld"], answer["gaps"]
        items = answer["items"]
        assert [i["evidence"]["object"]["native_id"] for i in items] == ["ev-adr-11", "ev-adr-12", "ev-adr-13"]
        for item in items:
            ev = item["evidence"]
            assert ev["schema"] == "evidence/v1" and ev["scope"]["repository"] == "case-a"
            assert len(ev["evidence_id"]) == 3 + 64 and ev["evidence_id"].startswith("ev-")
            assert ev["recorded_at"] == PREPARED["as_of"] and ev["locator"].startswith("https://")
        assert items[0]["excerpt"] == "Public text." and items[0]["evidence"]["sensitivity"] == "public"
        assert items[1]["evidence"]["sensitivity"] == "internal"
        assert "excerpt" not in items[2] and items[2]["excerpt_withheld"] == "permission"
        # Outward: only what the outward draft may use, and no withheld-excerpt gap for hidden items.
        status, outward = post(stub.endpoint, token, query("outward-readers"))
        assert status == 200 and [i["evidence"]["object"]["native_id"] for i in outward["items"]] == ["ev-adr-11"]
        assert outward["gaps"] == [] and outward["complete"] is True
        # Token: missing, wrong, and a longer one that starts with the right one.
        for bad in (None, "wrong", token + "x", token[:-1]):
            assert post(stub.endpoint, bad, query())[0] == 401, bad
        # Denied and missing look the same: another repository, an unknown audience.
        a = post(stub.endpoint, token, query(repo={**REPO_FOR_TEST, "repository": "other"}))
        b = post(stub.endpoint, token, query("nobody"))
        assert a == b and a[0] == 404, (a, b)
        assert post(stub.endpoint, token, query(), path="/v1/other")[0] == 404
        assert post(stub.endpoint, token, None, raw=b"{")[0] == 400
        status, error = post(stub.endpoint, token, query(schema="query-request/v9"))
        assert status == 400 and error["error"]["code"] == "unsupported_schema_version", error
        assert post(stub.endpoint, token, query(revision="HEAD"))[0] == 400
        # A null snapshot stays null.
    with KbStub({**PREPARED, "snapshot": None, "evidence": []}, token, REPO_FOR_TEST) as stub:
        status, answer = post(stub.endpoint, token, query())
        assert status == 200 and answer["snapshot"] is None and answer["items"] == [] and answer["complete"] is True
    try:
        post(stub.endpoint, token, query())
    except (urllib.error.URLError, OSError):
        pass
    else:
        raise AssertionError("the stub still answers after it stopped")


def clean_git_env() -> dict[str, str]:
    return {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}


def is_test_build(binary: Path) -> bool:
    """True for a `--features test-kb-config` build, which refuses `install user`; False for a normal
    one. The probe runs with a throwaway HOME, so a normal build installs into a folder that is
    deleted at once and the real home is never touched. Raises ValueError when it cannot tell."""
    home = tempfile.mkdtemp(prefix="kb-baseline-probe-")
    try:
        env = {"HOME": home, "PATH": os.environ.get("PATH", "")}
        done = subprocess.run([str(binary), "install", "user"], env=env, cwd=home, capture_output=True,
                              text=True, timeout=60, check=False)
    except (OSError, subprocess.TimeoutExpired) as err:
        raise ValueError(f"cannot run {binary} install user to tell its build kind: {err}") from err
    finally:
        shutil.rmtree(home, ignore_errors=True)
    if TEST_BUILD_MARKER in done.stderr:
        return True
    if done.returncode == 0:
        return False
    raise ValueError(f"cannot tell which build {binary} is: `install user` exited {done.returncode}: "
                     f"{done.stderr.strip()[-200:]}")


def run_git(repo: Path, *args: str) -> None:
    done = subprocess.run(["git", "-C", str(repo), *args], env=clean_git_env(), capture_output=True, text=True,
                          timeout=120, check=False)
    if done.returncode != 0:
        raise ValueError(f"git {' '.join(args[:2])} failed: {done.stderr.strip()[-200:]}")


def map_repo(repo: Path, base_sha: str, url: str) -> None:
    """Gives the prepared repository what repo-context-review needs to name it in the config: a remote
    with that URL and a default branch (`refs/remotes/origin/HEAD`) at the case's base commit. The base is
    on `main` in every prepared case, and the head is not in it, as for a pull request."""
    run_git(repo, "remote", "add", "origin", url)
    run_git(repo, "update-ref", "refs/remotes/origin/main", base_sha)
    run_git(repo, "symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main")


def private_dir(path: Path) -> Path:
    path.mkdir(mode=0o700)
    path.chmod(0o700)
    return path


def write_private(path: Path, text: str) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        handle.write(text)


def write_private_config(root: Path, endpoint: str, token: str, url: str, repo: dict) -> Path:
    """`root/config/kb.json` (0600, in a 0700 folder) and `root/secret/token` (0600, 0700 folder)."""
    secret = private_dir(root / "secret")
    write_private(secret / "token", token)
    config = {
        "endpoint": endpoint,
        "token_file": str(secret / "token"),
        "repos": {url: repo},
        "recipients_model": MODEL,
        "audiences": {"internal": AUDIENCE_INTERNAL, "outward": AUDIENCE_OUTWARD},
        "deadline_ms": 5000,
        "max_excerpt_chars": 4000,
    }
    folder = private_dir(root / "config")
    write_private(folder / "kb.json", json.dumps(config))
    return folder / "kb.json"


class KbSession:
    """What one kb run needs: the transport script, the environment that points the binary at the
    config, and the stub (for its request log)."""

    def __init__(self, root: Path, script: Path, stub: KbStub, config: Path):
        self.root, self.script, self.stub = root, script, stub
        self.out_dir = root / SAVED
        self.env = {CONFIG_VAR: str(config)}

    def write_checker(self, binary: Path, findings: Path) -> Path:
        """The no-argument wrapper the reviewer runs to check its findings: `check-findings --kb <each saved
        output, in number order> <findings>`, or plain `check-findings <findings>` while nothing is saved. The
        files are looked up when it runs, so one exact rule covers any number of outputs; `exec` keeps the
        exit status and output of the binary."""
        path = self.script.parent / CHECKER
        path.write_text(CHECKER_BODY.format(saved=shlex.quote(str(self.out_dir)), binary=shlex.quote(str(binary)),
                                            findings=shlex.quote(str(findings))), encoding="utf-8")
        path.chmod(0o755)
        return path

    def write_draft_checker(self, binary: Path, draft: Path, head: str, base: str) -> Path:
        """The no-argument wrapper the reviewer runs to check its code review draft: `check-draft --kind review
        --head <head> --base <base> --kb <saved output> <draft>`, once per saved output in number order, because
        `check-draft` takes one `--kb` file a call. It runs every check and exits with the status of the last
        one that failed, so the reviewer sees all the problems at once. While nothing is saved it runs plain
        `check-draft` without `--kb`, as repo-context-review's references/kb.md says for a run with no saved
        output. The files are looked up when it runs, so one exact rule covers any number of outputs."""
        path = self.script.parent / DRAFT_CHECKER
        path.write_text(DRAFT_CHECKER_BODY.format(
            saved=shlex.quote(str(self.out_dir)), binary=shlex.quote(str(binary)), draft=shlex.quote(str(draft)),
            head=shlex.quote(head), base=shlex.quote(base)), encoding="utf-8")
        path.chmod(0o755)
        return path

    def saved(self) -> list[Path]:
        """The outputs the shim kept, in call order (`1.json`, `2.json`, ...)."""
        found = [p for p in self.out_dir.glob("*.json") if p.stem.isdecimal()]
        return sorted(found, key=lambda p: int(p.stem))

    def used(self) -> bool:
        """Whether the reviewer ran the transport script. A run with nothing to ask (`kb_nothing_to_query`,
        for example a change that only adds files) sends no request, so the stub's log alone is not enough."""
        calls = self.root / CALLS
        return bool(self.stub.requests) or (calls.is_file() and calls.stat().st_size > 0)


CALLS = "script-calls"
CHECKER = "check-kb-findings"
CHECKER_BODY = """#!/bin/sh
set --
n=1
while [ -e {saved}/$n.json ]; do
  set -- "$@" --kb {saved}/$n.json
  n=$((n + 1))
done
exec {binary} check-findings "$@" {findings}
"""
DRAFT_CHECKER = "check-kb-draft"
DRAFT_CHECKER_BODY = """#!/bin/sh
status=0
n=1
while [ -e {saved}/$n.json ]; do
  {binary} check-draft --kind review --head {head} --base {base} --kb {saved}/$n.json {draft} || status=$?
  n=$((n + 1))
done
if [ "$n" -eq 1 ]; then
  exec {binary} check-draft --kind review --head {head} --base {base} {draft}
fi
exit "$status"
"""
SAVED = "kb-out"
# The call counts only when the real script ran and exited 0, so a script that cannot start does not.
# Standard output is passed through unchanged; on exit 0 it is also kept as the next free `N.json` in
# the saved folder (`ln` refuses an existing name, so two calls never take the same number), because the
# skill cites a knowledge base item only from an output that was saved. A failed run saves nothing.
SHIM = """#!/bin/sh
tmp=$(mktemp {saved}/.tmp.XXXXXX) || exit 1
{real} "$@" > "$tmp"
status=$?
cat "$tmp"
if [ "$status" -eq 0 ]; then
  printf '.' >> {calls}
  n=1
  while ! ln "$tmp" {saved}/$n.json 2>/dev/null; do
    if [ ! -e {saved}/$n.json ]; then
      echo "repo-context-review-kb shim: cannot save the output; it is not in the saved folder" >&2
      break
    fi
    n=$((n + 1))
  done
fi
rm -f "$tmp"
exit "$status"
"""


@contextlib.contextmanager
def kb_session(parent: Path, prepared: dict, case: str, repo_dir: Path, base_sha: str, rcr_binary: Path,
               script_source: Path):
    """A private folder under `parent` with the config, the token, the stub and a `bin/` that holds the
    transport script beside a link to the test binary (the script only runs the binary beside itself).
    Everything is removed when the block ends, whether or not it failed. Raises ValueError."""
    root = Path(tempfile.mkdtemp(prefix="kb-baseline-kb.", dir=parent))
    try:
        root.chmod(0o700)
        inside = subprocess.run(["git", "-C", str(root), "rev-parse", "--is-inside-work-tree"], env=clean_git_env(),
                                capture_output=True, text=True, check=False)
        if inside.returncode == 0:
            raise ValueError(f"{root} is inside a Git work tree, where repo-context-review refuses the config; "
                             "pass --work with a directory outside any repository")
        repo = {"org": ORG, "provider_instance": PROVIDER_INSTANCE, "repository": case}
        url = f"https://{PROVIDER_INSTANCE}/{ORG}/{case}"
        bin_dir = private_dir(root / "bin")
        (bin_dir / "repo-context-review").symlink_to(rcr_binary)
        # The real script sits beside the binary under another name; the name the reviewer runs is a shim
        # that notes each call in the private folder, then hands over with the same arguments.
        real = bin_dir / "repo-context-review-kb.real"
        shutil.copyfile(script_source, real)
        real.chmod(0o755)
        script = bin_dir / "repo-context-review-kb"
        private_dir(root / SAVED)
        script.write_text(SHIM.format(calls=shlex.quote(str(root / CALLS)), real=shlex.quote(str(real)),
                                      saved=shlex.quote(str(root / SAVED))), encoding="utf-8")
        script.chmod(0o755)
        map_repo(repo_dir, base_sha, url)
        token = secrets.token_urlsafe(24)
        with KbStub(prepared, token, repo) as stub:
            config = write_private_config(root, stub.endpoint, token, url, repo)
            yield KbSession(root, script, stub, config)
    finally:
        shutil.rmtree(root, ignore_errors=True)


FAKE_RCR_BIN = """#!{python}
import os, sys
if sys.argv[1:3] == ["install", "user"]:
    if os.path.exists(__file__ + ".test"):
        print("This is a test-only build (cargo feature test-kb-config) and cannot be installed.", file=sys.stderr)
        sys.exit(1)
    os.makedirs(os.path.join(os.environ["HOME"], ".claude"))
    sys.exit(0 if not os.path.exists(__file__ + ".broken") else 3)
"""


def mode(path: Path) -> int:
    return stat.S_IMODE(path.stat().st_mode)


def git(repo: Path, *args: str) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    done = subprocess.run(["git", "-C", str(repo), *args], env=env, capture_output=True, text=True, check=True)
    return done.stdout.strip()


def make_case_repo(repo: Path) -> tuple[str, str]:
    """A repository like a prepared one: `main` is the base, `topic` (checked out) the head."""
    repo.mkdir(parents=True)
    git(repo, "init", "-q", "-b", "main")
    for name, value in (("user.name", "t"), ("user.email", "t@example.invalid"), ("commit.gpgsign", "false")):
        git(repo, "config", name, value)
    (repo / "a.txt").write_text("1", encoding="utf-8")
    git(repo, "add", ".")
    git(repo, "commit", "-q", "-m", "init")
    base = git(repo, "rev-parse", "HEAD")
    git(repo, "checkout", "-q", "-b", "topic")
    (repo / "a.txt").write_text("2", encoding="utf-8")
    git(repo, "commit", "-q", "-am", "head")
    return base, git(repo, "rev-parse", "HEAD")


def self_test_session(root: Path) -> None:
    # Ids: readable case ids are hashed into `ev-<64 hex>` and map back.
    assert id_map(PREPARED) == {evidence_id(r["evidence_id"]): r["evidence_id"] for r in PREPARED["evidence"]}
    assert evidence_id("ev-adr-11") != evidence_id("ev-adr-12") and len(evidence_id("x")) == 67

    # Build detection from the `install user` refusal, in a throwaway HOME (the real one is never touched).
    fake = root / "rcr"
    fake.write_text(FAKE_RCR_BIN.format(python=sys.executable), encoding="utf-8")
    fake.chmod(0o755)
    real_home = os.environ.get("HOME")
    probes_before = set(Path(tempfile.gettempdir()).glob("kb-baseline-probe-*"))
    marker = Path(str(fake) + ".test")
    marker.write_text("", encoding="utf-8")
    assert is_test_build(fake) is True
    marker.unlink()
    assert is_test_build(fake) is False
    assert os.environ.get("HOME") == real_home
    marker = Path(str(fake) + ".broken")
    marker.write_text("", encoding="utf-8")
    try:
        is_test_build(fake)
    except ValueError:
        pass
    else:
        raise AssertionError("an unreadable probe result must not count as a build kind")
    marker.unlink()
    # Only this test's probes: another run may be probing at the same time.
    left = set(Path(tempfile.gettempdir()).glob("kb-baseline-probe-*")) - probes_before
    assert not left, f"probe HOME left behind: {left}"

    repo = root / "repo"
    base, _head = make_case_repo(repo)
    url = f"https://{PROVIDER_INSTANCE}/{ORG}/case-a"
    map_repo(repo, base, url)
    assert git(repo, "remote", "get-url", "origin") == url
    assert git(repo, "rev-parse", "refs/remotes/origin/HEAD") == base
    assert git(repo, "symbolic-ref", "refs/remotes/origin/HEAD") == "refs/remotes/origin/main"
    assert git(repo, "merge-base", "HEAD", "refs/remotes/origin/HEAD") == base

    # Mapping twice is refused (a prepared repository has no remote); the sessions below start clean.
    try:
        map_repo(repo, base, url)
    except ValueError:
        pass
    else:
        raise AssertionError("a second map_repo must not silently succeed")
    git(repo, "remote", "remove", "origin")

    script_src = root / "kb-script"
    script_src.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    parent = root / "parent"
    parent.mkdir()
    seen = {}
    with kb_session(parent, PREPARED, "case-a", repo, base, fake, script_src) as session:
        seen["root"] = session.root
        config = Path(session.env[CONFIG_VAR])
        assert list(session.env) == [CONFIG_VAR] and config.is_absolute() and config.name == "kb.json"
        assert mode(session.root) == 0o700 and mode(config.parent) == 0o700 and mode(config) == 0o600
        data = json.loads(config.read_text(encoding="utf-8"))
        token_file = Path(data["token_file"])
        assert mode(token_file) == 0o600 and mode(token_file.parent) == 0o700 and token_file.is_file()
        assert not token_file.is_symlink() and not config.is_symlink()
        token = token_file.read_text(encoding="utf-8")
        assert re.fullmatch(r"[A-Za-z0-9_-]{20,}", token), "one printable token with no newline, quote or backslash"
        assert data["endpoint"] == session.stub.endpoint and data["endpoint"].startswith("http://127.0.0.1:")
        assert data["repos"] == {url: {"org": ORG, "provider_instance": PROVIDER_INSTANCE, "repository": "case-a"}}
        assert data["audiences"] == {"internal": AUDIENCE_INTERNAL, "outward": AUDIENCE_OUTWARD}
        assert set(data) == {"endpoint", "token_file", "repos", "recipients_model", "audiences", "deadline_ms",
                             "max_excerpt_chars"}
        # Nothing of it is inside the repository, and the script sits beside the binary link.
        assert not any(p == repo or repo in p.parents for p in (config, token_file, session.script))
        assert (session.script.parent / "repo-context-review").resolve() == fake.resolve()
        real = session.script.parent / "repo-context-review-kb.real"
        assert real.read_text(encoding="utf-8") == script_src.read_text(encoding="utf-8")
        assert os.access(session.script, os.X_OK) and os.access(real, os.X_OK)
        # The shim notes the call; a run that asks nothing still counts as using the knowledge base.
        assert not session.used()
        # A real script that fails does not count; one that exits 0 does.
        real.write_text("#!/bin/sh\nexit 7\n", encoding="utf-8")
        assert subprocess.run([str(session.script)], capture_output=True, check=False).returncode == 7
        assert not session.used()
        real.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        assert subprocess.run([str(session.script), "--version"], capture_output=True, check=False).returncode == 0
        assert session.used()
        assert session.saved() == [session.out_dir / "1.json"], "the run that exited 0 is the only saved one"
        # Standard output passes through unchanged, standard error too, and each success is kept in order.
        real.write_text("#!/bin/sh\nprintf '{\"a\": 1}\\n'\necho warn >&2\n", encoding="utf-8")
        done = subprocess.run([str(session.script)], capture_output=True, text=True, check=False)
        assert (done.returncode, done.stdout, done.stderr) == (0, '{"a": 1}\n', "warn\n"), done
        assert [p.name for p in session.saved()] == ["1.json", "2.json"]
        assert session.saved()[1].read_text(encoding="utf-8") == '{"a": 1}\n'
        assert mode(session.out_dir) == 0o700 and mode(session.saved()[1]) == 0o600
        # A failing run prints what it printed and keeps nothing; no temporary file stays behind.
        real.write_text("#!/bin/sh\necho partial\nexit 4\n", encoding="utf-8")
        done = subprocess.run([str(session.script)], capture_output=True, text=True, check=False)
        assert (done.returncode, done.stdout) == (4, "partial\n")
        assert len(session.saved()) == 2 and len(list(session.out_dir.iterdir())) == 2
        # The wrapper lists every saved output in order, and gives the binary's status and output back.
        fake_bin = session.root / "fake-rcr"
        fake_bin.write_text('#!/bin/sh\necho "$@"\nexit 3\n', encoding="utf-8")
        fake_bin.chmod(0o755)
        checker = session.write_checker(fake_bin, Path("/w/findings"))
        done = subprocess.run([str(checker)], capture_output=True, text=True, check=False)
        want = f"check-findings --kb {session.out_dir}/1.json --kb {session.out_dir}/2.json /w/findings\n"
        assert (done.returncode, done.stdout) == (3, want), done
        assert checker.parent == session.script.parent and mode(checker) == 0o755
        # The draft wrapper runs check-draft once per saved output (it takes one --kb a call), all of them,
        # and gives the last failing status; with nothing saved it runs plain check-draft.
        draft_head, draft_base = "h" * 40, "b" * 40
        fake_bin.write_text('#!/bin/sh\necho "$@"\ncase "$*" in *1.json*) exit 3;; *2.json*) exit 5;; esac\n',
                            encoding="utf-8")
        drafter = session.write_draft_checker(fake_bin, Path("/w/draft.md"), draft_head, draft_base)
        done = subprocess.run([str(drafter)], capture_output=True, text=True, check=False)
        line = f"check-draft --kind review --head {draft_head} --base {draft_base}"
        want = (f"{line} --kb {session.out_dir}/1.json /w/draft.md\n{line} --kb {session.out_dir}/2.json /w/draft.md\n")
        assert (done.returncode, done.stdout) == (5, want), done
        assert drafter.parent == session.script.parent and mode(drafter) == 0o755
        fake_bin.write_text('#!/bin/sh\necho "$@"\ncase "$*" in *1.json*) exit 3;; esac\n', encoding="utf-8")
        done = subprocess.run([str(drafter)], capture_output=True, text=True, check=False)
        assert done.returncode == 3, "a later passing check does not hide an earlier failure"
        fake_bin.write_text('#!/bin/sh\necho "$@"\ncase "$*" in *--kb*) ;; *) exit 4;; esac\n', encoding="utf-8")
        moved = session.root / "moved"
        session.out_dir.rename(moved)
        session.out_dir.mkdir(mode=0o700)
        done = subprocess.run([str(drafter)], capture_output=True, text=True, check=False)
        assert (done.returncode, done.stdout) == (4, f"{line} /w/draft.md\n"), done
        session.out_dir.rmdir()
        moved.rename(session.out_dir)
        # A save that fails keeps the real exit status and says so on standard error.
        real.write_text(f"#!/bin/sh\nchmod 500 {session.out_dir}\necho out\n", encoding="utf-8")
        done = subprocess.run([str(session.script)], capture_output=True, text=True, check=False)
        session.out_dir.chmod(0o700)
        assert (done.returncode, done.stdout) == (0, "out\n") and "cannot save the output" in done.stderr, done
        assert len(session.saved()) == 2
        assert not str(session.root).startswith(str(repo))
        status, _ = post(session.stub.endpoint, token, query())
        assert status == 200
        endpoint = session.stub.endpoint
    assert not seen["root"].exists(), "config and token must be deleted after the run"
    try:
        post(endpoint, token, query())
    except (urllib.error.URLError, OSError):
        pass
    else:
        raise AssertionError("the stub outlived its run")

    # Also on failure.
    git(repo, "remote", "remove", "origin")
    try:
        with kb_session(parent, PREPARED, "case-a", repo, base, fake, script_src) as session:
            seen["failed"] = session.root
            raise RuntimeError("claude failed")
    except RuntimeError:
        pass
    assert not seen["failed"].exists() and not list(parent.iterdir())

    git(repo, "remote", "remove", "origin")
    # A private folder inside a Git work tree is refused: repo-context-review would refuse the config.
    try:
        with kb_session(repo, PREPARED, "case-a", repo, base, fake, script_src):
            raise AssertionError("a session inside a repository must be refused")
    except ValueError:
        pass
    assert not [p for p in repo.iterdir() if p.name.startswith("kb-baseline-kb.")]


def real_checkout():
    """(test binary, transport script) of the repo-context-review checkout named by
    KB_SELFTEST_RCR_CHECKOUT, or None, after saying why the real transport check is skipped."""
    checkout = os.environ.get("KB_SELFTEST_RCR_CHECKOUT")
    if not checkout:
        print("kb_stub.py: real transport check skipped (set KB_SELFTEST_RCR_CHECKOUT to a repo-context-review "
              "checkout with a test build in target/debug)")
        return None
    binary = Path(checkout) / "target" / "debug" / "repo-context-review"
    script_source = Path(checkout) / "scripts" / "repo-context-review-kb"
    if shutil.which("curl") is None or shutil.which("jq") is None:
        print("kb_stub.py: real transport check skipped: it needs curl and jq")
        return None
    assert binary.is_file() and script_source.is_file(), (binary, script_source)
    assert is_test_build(binary), f"{binary} is not the test build"
    return binary, script_source


def self_test_real_transport(root: Path) -> None:
    """Opt-in: with KB_SELFTEST_RCR_CHECKOUT set to a repo-context-review checkout whose
    `target/debug/repo-context-review` is the test build, the real transport script talks to the stub
    through the private config, and the real `kb-check` reads the answers. Loopback only."""
    found = real_checkout()
    if found is None:
        return
    binary, script_source = found
    repo = root / "real" / "repo"
    base, head = make_case_repo(repo)
    with kb_session(root, PREPARED, "case-a", repo, base, binary, script_source) as session:
        env = {**clean_git_env(), **session.env}
        done = subprocess.run([str(session.script), "review", "--base", base, "--head", head], cwd=repo, env=env,
                              capture_output=True, text=True, timeout=120, check=False)
        assert done.returncode == 0, done.stderr
        out = json.loads(done.stdout)
        assert out["enabled"] is True and out["gaps"] == [], out
        internal, outward = out["results"]
        assert (internal["use"], outward["use"]) == ("internal", "outward")
        assert internal["result"]["status"] == "partial", internal  # the withheld excerpt is a gap
        assert [g["code"] for g in internal["result"]["gaps"]] == ["kb_excerpt_withheld"]
        assert [i["object"]["native_id"] for i in internal["result"]["items"]] == ["ev-adr-11", "ev-adr-12", "ev-adr-13"]
        assert outward["result"]["status"] == "ok"
        assert [(i["object"]["native_id"], i["use"]) for i in outward["result"]["items"]] == [("ev-adr-11", "outward")]
        assert [r["audience"] for r in session.stub.requests] == [AUDIENCE_INTERNAL, AUDIENCE_OUTWARD]
        assert all(r["revision"] == base for r in session.stub.requests)
        # A token file open to others switches the client off in the binary; the stub is never asked.
        token_file = Path(json.loads(Path(session.env[CONFIG_VAR]).read_text(encoding="utf-8"))["token_file"])
        token_file.chmod(0o644)
        before = len(session.stub.requests)
        done = subprocess.run([str(session.script), "review", "--base", base, "--head", head], cwd=repo, env=env,
                              capture_output=True, text=True, timeout=120, check=False)
        off = json.loads(done.stdout)
        assert off["enabled"] is False and off["reason"] == "config_rejected", off
        assert len(session.stub.requests) == before
    print("kb_stub.py: real transport check ok")


def check_denied_missing_stub(denied: dict, missing: dict) -> None:
    """The stub answers the denied state and the missing state of a record the same way, byte for byte.
    `denied` is the prepared input of a case whose record exists but the caller may not see (prepare
    already left it out); `missing` is that case with the record deleted. Both audiences are asked."""
    assert denied["case"] == missing["case"], (denied["case"], missing["case"])
    repo = {**REPO_FOR_TEST, "repository": denied["case"]}
    token = "tok-0123456789abcdef"
    answers = []
    for prepared in (denied, missing):
        with KbStub(prepared, token, repo) as stub:
            answers.append([post_bytes(stub.endpoint, token, query(audience, repo=repo))
                            for audience in (AUDIENCE_INTERNAL, AUDIENCE_OUTWARD)])
    assert all(status == 200 for status, _ in answers[0]), answers[0]
    assert answers[0] == answers[1], f"{denied['case']}: the stub tells a denied record from a missing one"


def check_denied_missing_real(root: Path, denied: dict, missing: dict) -> None:
    """With the real test build (see `real_checkout`), `repo-context-review-kb review` prints the same
    bytes, `kb-check` gaps included, for the denied state and the missing state."""
    found = real_checkout()
    if found is None:
        return
    binary, script_source = found
    case = denied["case"]
    repo = root / "denied-missing" / case / "repo"
    base, head = make_case_repo(repo)
    twin = root / "denied-missing" / case / "repo-missing"
    shutil.copytree(repo, twin, symlinks=True)  # same commits, so the output can be compared byte for byte
    outputs = []
    for prepared, work in ((denied, repo), (missing, twin)):
        with kb_session(root, prepared, case, work, base, binary, script_source) as session:
            env = {**clean_git_env(), **session.env}
            done = subprocess.run([str(session.script), "review", "--base", base, "--head", head], cwd=work, env=env,
                                  capture_output=True, text=True, timeout=120, check=False)
            assert done.returncode == 0, done.stderr
            answer = json.loads(done.stdout)
            assert answer["enabled"] is True, done.stdout
            # The comparison means something only when the stub was asked and answered: equal error gaps
            # from two failed queries would pass without testing the knowledge base answers.
            assert session.stub.requests, f"{case}: the transport sent no query"
            assert answer["results"] and all(r["result"]["status"] in ("ok", "partial") for r in answer["results"]), done.stdout
            outputs.append(done.stdout)
    assert outputs[0] == outputs[1], f"{case}: kb-check tells a denied record from a missing one"
    print(f"kb_stub.py: {case}: real transport output is identical for denied and missing")


def check_denied_missing(denied_input: Path, missing_input: Path) -> None:
    """Both levels for one case, from the `input.json` files `kb-baseline prepare` wrote."""
    denied = json.loads(denied_input.read_text(encoding="utf-8"))
    missing = json.loads(missing_input.read_text(encoding="utf-8"))
    check_denied_missing_stub(denied, missing)
    root = Path(tempfile.mkdtemp(prefix="kb-baseline-denied-missing-"))
    try:
        check_denied_missing_real(root, denied, missing)
    finally:
        shutil.rmtree(root, ignore_errors=True)
    print(f"kb_stub.py: {denied['case']}: denied and missing answers are identical")


def self_test_denied_missing(root: Path) -> None:
    """The check passes for equal states and fails when the denied state shows anything the missing one
    does not (a record, a withheld-excerpt gap, a different snapshot)."""
    base = {**PREPARED, "case": "case-a"}
    check_denied_missing_stub(base, json.loads(json.dumps(base)))
    leaks = (
        {**base, "evidence": base["evidence"] + [{"evidence_id": "ev-adr-99", "outward_ok": True,
                                                   "excerpt_withheld": False}]},
        {**base, "evidence": base["evidence"][:2]},
        {**base, "snapshot": None},
    )
    for other in leaks:
        try:
            check_denied_missing_stub(base, other)
        except AssertionError:
            continue
        raise AssertionError("a denied state that differs from the missing one passed")
    try:
        check_denied_missing_stub(base, {**base, "case": "other"})
    except AssertionError:
        pass
    else:
        raise AssertionError("two different cases were compared")
    check_denied_missing_real(root, base, json.loads(json.dumps(base)))


def self_test() -> None:
    self_test_stub()
    root = Path(tempfile.mkdtemp(prefix="kb-baseline-self-test-kb-"))
    try:
        self_test_session(root)
        self_test_real_transport(root)
        self_test_denied_missing(root)
    finally:
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--denied-missing"] and len(sys.argv) == 4:
        check_denied_missing(Path(sys.argv[2]), Path(sys.argv[3]))
    elif len(sys.argv) == 1:
        self_test()
        print("kb_stub.py self-test: ok")
    else:
        sys.exit("usage: kb_stub.py [--denied-missing <denied input.json> <missing input.json>]")
