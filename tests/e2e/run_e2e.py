"""Black-box E2E suite: drive the real `nur` binary against a scripted provider.

Every scenario runs `nur run` in a throwaway home and workspace, with a fake
OpenAI-compatible server (fake_provider.py) standing in for the model. Checks
are on what a user can observe - files on disk, stdout, exit code - and on
what nur actually sent the model (tool results fed back, request count).

Each run leaves a repeatable artifact under target/e2e/: per-scenario stdout,
stderr, the full request log and a report, plus target/e2e/report.md.

Usage:
  python tests/e2e/run_e2e.py [--bin PATH] [scenario-name ...]
The binary defaults to target/release/nur(.exe), then target/debug, then PATH.
"""

import argparse
import errno
import hashlib
import json
import os
import platform
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
OUT = ROOT / "target" / "e2e"
EXE = ".exe" if os.name == "nt" else ""
TIMEOUT_SECS = 180
WARM_CACHE = OUT / ".warm-cache"


def save_warm_index(nur_home):
    """Keep the newest scenario's skill index, with the home it was built in."""
    index = nur_home / "cache" / "skills-index.json"
    if index.exists():
        WARM_CACHE.mkdir(parents=True, exist_ok=True)
        shutil.copy(index, WARM_CACHE / index.name)
        (WARM_CACHE / "home.txt").write_text(str(nur_home), encoding="utf-8")


def load_warm_index(nur_home):
    """Seed a scenario's home with the saved index, its paths moved there.

    The index records its roots, one of which is `<NUR_HOME>/skills`; copied
    verbatim it never matches a new home, so every scenario rescanned cold."""
    index, origin = WARM_CACHE / "skills-index.json", WARM_CACHE / "home.txt"
    if not (index.exists() and origin.exists()):
        return
    old = origin.read_text(encoding="utf-8")
    data = json.loads(index.read_text(encoding="utf-8"))
    move = lambda path: str(nur_home) + path[len(old):] if path.startswith(old) else path
    for entry in data.get("roots", []) + data.get("skills", []) + data.get("files", []):
        entry["path"] = move(entry["path"])
    (nur_home / "cache").mkdir(parents=True, exist_ok=True)
    (nur_home / "cache" / "skills-index.json").write_text(json.dumps(data), encoding="utf-8")


def find_binary(explicit):
    if explicit:
        # Scenarios change cwd to a throwaway workspace. Resolve while still
        # in the caller's directory; Unix exec resolves relative paths after cwd.
        return Path(explicit).expanduser().resolve()
    for profile in ("release", "debug"):
        candidate = ROOT / "target" / profile / f"nur{EXE}"
        if candidate.exists():
            return candidate
    found = shutil.which("nur")
    if not found:
        sys.exit("no nur binary: build it or pass --bin")
    return Path(found)


def spawn_process(*args, **kwargs):
    proc = subprocess.Popen(*args, **kwargs)
    if os.name == "nt":
        # The uv/venv launcher may own a second interpreter. Track the owned
        # tree natively so test cleanup cannot stall in taskkill's WMI lookup.
        import ctypes
        from ctypes import wintypes
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
        kernel.CreateJobObjectW.restype = wintypes.HANDLE
        kernel.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        kernel.AssignProcessToJobObject.restype = wintypes.BOOL
        kernel.TerminateJobObject.argtypes = [wintypes.HANDLE, wintypes.UINT]
        kernel.TerminateJobObject.restype = wintypes.BOOL
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        kernel.CloseHandle.restype = wintypes.BOOL
        job = kernel.CreateJobObjectW(None, None)
        if job and kernel.AssignProcessToJobObject(job, int(proc._handle)):
            proc._nur_job = (kernel, job)
        elif job:
            kernel.CloseHandle(job)
    return proc


def start_provider(script, workdir, mcp=None):
    script_file = workdir / "script.json"
    script_file.write_text(json.dumps(script), encoding="utf-8")
    log = workdir / "requests.jsonl"
    log.write_text("", encoding="utf-8")
    port_file = workdir / "port"
    argv = [sys.executable, str(HERE / "fake_provider.py"), str(script_file), str(log), str(port_file)]
    if mcp is not None:
        # The same server also plays a remote MCP server (see FakeMcp).
        (workdir / "mcp.json").write_text(json.dumps(mcp), encoding="utf-8")
        (workdir / "mcp.jsonl").write_text("", encoding="utf-8")
        argv += [str(workdir / "mcp.json"), str(workdir / "mcp.jsonl")]
    proc = spawn_process(argv)
    # Binding itself is instant (LoopbackHTTPServer skips the reverse-DNS
    # lookup that stalled macOS runners past the old 10s); the margin is for a
    # cold interpreter on a loaded runner, and the error says which way it failed.
    deadline = time.time() + 30
    while not (port_file.exists() and port_file.read_text().strip()):
        code = proc.poll()
        if code is not None:
            raise RuntimeError(f"fake provider exited with {code} before binding")
        if time.time() > deadline:
            stop_tree(proc)
            raise RuntimeError("fake provider did not bind within 30s")
        time.sleep(0.05)
    return proc, int(port_file.read_text()), log


def stop_tree(proc):
    """Kill a process and its children. On Windows sys.executable can be a venv
    launcher whose real interpreter is a child that plain kill() leaves running."""
    if proc.poll() is not None and not getattr(proc, "_nur_job", None):
        return
    if os.name == "nt":
        tracking = getattr(proc, "_nur_job", None)
        if tracking:
            kernel, job = tracking
            kernel.TerminateJobObject(job, 1)
            kernel.CloseHandle(job)
            del proc._nur_job
        else:
            try:
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(proc.pid)], capture_output=True, timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
    else:
        proc.kill()
    if proc.poll() is None:
        proc.kill()
    proc.wait(timeout=5)


def isolated_env(home, port, warm_skills=True):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("NUR_", "OPENAI_", "ANTHROPIC_", "ENCLAVE_"))}
    # Reduced motion auto-detects Orca panes and SSH from the environment; the
    # suites assert full ambient animation, so the terminal that launched the
    # harness must not decide it.
    for marker in ("ORCA_PANE_KEY", "SSH_TTY", "SSH_CONNECTION"):
        env.pop(marker, None)
    env.update(
        {
            "NUR_HOME": str(home / ".nur"),
            # nur's home_dir() takes NUR_HOME's parent first, then HOME, then
            # USERPROFILE, on every OS: the real ~ (vendor CLI sessions,
            # ~/.agents/skills, ~/.optmem) is hidden from every scenario.
            "HOME": str(home),
            "USERPROFILE": str(home),
            "NUR_SKIP_BOOTSTRAP": "1",
            "NUR_SKIP_AUTO_UPDATE": "1",
            "NUR_NO_BROWSER": "1",
            "NUR_DISABLE_UPDATES": "1",
            "NUR_PRICING_OFF": "1",
            "NUR_MODELS_DEV_OFF": "1",
            "NO_COLOR": "1",
        }
    )
    nur_home = home / ".nur"
    nur_home.mkdir(parents=True, exist_ok=True)
    # The skill index scans every global skill root cold (thousands of files
    # on a developer machine). Reuse the last scenario's index so the suite
    # measures nur, not one cold scan per scenario. The startup and regression
    # suites hold the index builder's lease to test indexing, so they start
    # cold (warm_skills=False): a usable index would make skills ready at once.
    if warm_skills:
        load_warm_index(nur_home)
    (nur_home / "config.toml").write_text(
        f'provider = "vllm"\nbase_url = "http://127.0.0.1:{port}/v1"\nmodel = "e2e-model"\n',
        encoding="utf-8",
    )
    return env


def tool_messages(request):
    out = [str(m.get("content", "")) for m in request.get("messages", []) if m.get("role") == "tool"]
    out += [str(item.get("output", "")) for item in request.get("input", []) if isinstance(item, dict) and item.get("type") == "function_call_output"]
    for message in request.get("messages", []):
        content = message.get("content", [])
        if isinstance(content, list):
            out += [str(item.get("content", "")) for item in content if item.get("type") == "tool_result"]
    return out


def check_mcp(expect, mcp_requests):
    """What nur sent the remote MCP server: bearer, method order, call arguments."""
    failures = []
    bearer = expect.get("bearer")
    if bearer and any(r.get("auth") != f"Bearer {bearer}" for r in mcp_requests):
        failures.append("an MCP request lacked the expected bearer key")
    methods = [r.get("method") for r in mcp_requests]
    if "methods" in expect and methods != expect["methods"]:
        failures.append(f"MCP methods {methods}, expected {expect['methods']}")
    for tool, arguments in expect.get("call_arguments", {}).items():
        calls = [(r.get("params") or {}) for r in mcp_requests if r.get("method") == "tools/call"]
        if not any(c.get("name") == tool and c.get("arguments") == arguments for c in calls):
            failures.append(f"no tools/call of {tool} with {arguments!r}")
    return failures


def check_headers(rules, requests):
    """`present` / `absent` on every request, `stable` identical across them."""
    failures = []
    for n, request in enumerate(requests, 1):
        headers = request.get("_headers") or {}
        for name in rules.get("present", []):
            if not headers.get(name.lower()):
                failures.append(f"request {n} lacks the {name} header")
        for name in rules.get("absent", []):
            if name.lower() in headers:
                failures.append(f"request {n} sends the {name} header")
    for name in rules.get("stable", []):
        seen = {(r.get("_headers") or {}).get(name.lower()) for r in requests}
        if len(seen) > 1:
            failures.append(f"{name} changed between requests: {sorted(map(str, seen))}")
    # `rotating_bearer`: every request authenticates with one of these keys,
    # and consecutive requests use different ones (key rotation).
    keys = rules.get("rotating_bearer")
    if keys:
        used = [((r.get("_headers") or {}).get("authorization") or "").removeprefix("Bearer ") for r in requests]
        for n, key in enumerate(used, 1):
            if key not in keys:
                failures.append(f"request {n} used an unexpected key")
        for n in range(1, len(used)):
            if used[n] == used[n - 1]:
                failures.append(f"request {n + 1} reused the key of request {n}")
    return failures


def cached_prefix_of(request):
    """What a provider caches ahead of the conversation: system text + tools.

    Responses sends `instructions`, Anthropic `system`, Chat Completions a
    leading system message. The tool roster follows it in every one of them.
    """
    system = request.get("instructions") or request.get("system") or ""
    if not system:
        first = (request.get("messages") or [{}])[0]
        if first.get("role") == "system":
            system = first.get("content") or ""
    return json.dumps([system, request.get("tools")], ensure_ascii=False, sort_keys=True)


def check_stable_prefix(requests):
    """The prefix must be byte-identical across a session.

    Providers cache by prefix, so one changed byte in the system prompt or the
    tool roster re-bills system + tools + the whole conversation after them.
    Per-turn state belongs in the final input item, never up here.
    """
    prefixes = [cached_prefix_of(r) for r in requests]
    changes = [n for n in range(1, len(prefixes)) if prefixes[n] != prefixes[n - 1]]
    if not changes:
        return []
    n = changes[0]
    before, after = prefixes[n - 1], prefixes[n]
    at = next((i for i in range(min(len(before), len(after))) if before[i] != after[i]), 0)
    return [
        f"cached prefix changed at request {n + 1} ({len(changes)} times in "
        f"{len(requests)} requests), first difference: "
        f"{before[at:at + 120]!r} vs {after[at:at + 120]!r}"
    ]


def check_json_object(text, rule, label):
    """`equals` compares listed keys exactly; `contains` wants a substring in
    a string field; `keys` must be present (any value, including null)."""
    try:
        obj = json.loads(text)
    except json.JSONDecodeError as e:
        return [f"{label} is not one JSON object ({e}): {text[:200]!r}"]
    if not isinstance(obj, dict):
        return [f"{label} is not a JSON object: {text[:200]!r}"]
    failures = []
    for key, want in rule.get("equals", {}).items():
        if obj.get(key) != want:
            failures.append(f"{label} {key}={obj.get(key)!r}, expected {want!r}")
    for key, needle in rule.get("contains", {}).items():
        value = obj.get(key)
        if not isinstance(value, str) or needle not in value:
            failures.append(f"{label} {key} lacks {needle!r}: {value!r}")
    for key in rule.get("keys", []):
        if key not in obj:
            failures.append(f"{label} lacks key {key!r}")
    for key in rule.get("non_null", []):
        if obj.get(key) is None:
            failures.append(f"{label} {key} is null")
    return failures


def check(scenario, result, workspace, requests, mcp_requests=()):
    expect = scenario.get("expect", {})
    failures = check_mcp(expect["mcp"], list(mcp_requests)) if "mcp" in expect else []
    if "max_request_gap_seconds" in expect:
        times = [request.get("_received_at_seconds") for request in requests]
        if len(times) < 2 or any(value is None for value in times):
            failures.append("missing provider receipt times for the shell deadline check")
        elif max(right - left for left, right in zip(times, times[1:])) > expect["max_request_gap_seconds"]:
            failures.append("tool execution exceeded the allowed model request interval")
    if result.returncode != expect.get("exit_code", 0):
        failures.append(f"exit code {result.returncode}, expected {expect.get('exit_code', 0)}")
    for needle in expect.get("stdout_contains", []):
        if needle not in result.stdout:
            failures.append(f"stdout lacks {needle!r}")
    for needle in expect.get("stdout_lacks", []):
        if needle in result.stdout:
            failures.append(f"stdout contains {needle!r}")
    for needle in expect.get("stderr_contains", []):
        if needle not in result.stderr:
            failures.append(f"stderr lacks {needle!r}")
    for needle in expect.get("stderr_lacks", []):
        if needle in result.stderr:
            failures.append(f"stderr contains {needle!r}")
    for rule in expect.get("stdout_count", []):
        seen = result.stdout.count(rule["needle"])
        if "max" in rule and seen > rule["max"]:
            failures.append(f"stdout contains {rule['needle']!r} {seen} times, allowed {rule['max']}")
        if "min" in rule and seen < rule["min"]:
            failures.append(f"stdout contains {rule['needle']!r} {seen} times, expected at least {rule['min']}")
    # `--output-format json`: stdout is exactly one JSON object.
    if "stdout_json" in expect:
        failures += check_json_object(result.stdout.strip(), expect["stdout_json"], "stdout")
    # `--output-format stream-json`: every line is a JSON object; the rule
    # names the event types that must appear and checks the final object.
    if "stdout_jsonl" in expect:
        rule = expect["stdout_jsonl"]
        lines = [line for line in result.stdout.splitlines() if line.strip()]
        objects = []
        for line in lines:
            try:
                objects.append(json.loads(line))
            except json.JSONDecodeError:
                failures.append(f"stdout line is not JSON: {line[:120]!r}")
        types = [o.get("type") for o in objects if isinstance(o, dict)]
        for wanted in rule.get("types", []):
            if wanted not in types:
                failures.append(f"stdout events lack type {wanted!r}: {types}")
        if objects and "last" in rule:
            failures += check_json_object(lines[-1], rule["last"], "last stdout line")
    protocol = expect.get("protocol")
    if protocol and any(not r.get("_path", "").endswith("/" + protocol) for r in requests):
        failures.append(f"requests used the wrong wire protocol, expected {protocol}")
    # `requests_lack` is about what the *model* sees, so the recorded headers
    # (which carry the provider key) are not part of the haystack.
    sent = "\n".join(json.dumps({k: v for k, v in r.items() if k != "_headers"}) for r in requests)
    failures += check_headers(expect.get("headers", {}), requests)
    if expect.get("stable_prefix"):
        failures += check_stable_prefix(requests)
    if "min_requests" in expect and len(requests) < expect["min_requests"]:
        failures.append(f"only {len(requests)} requests, expected at least {expect['min_requests']}")
    if expect.get("last_request_max_envelope_chars") and requests:
        request = {key: value for key, value in requests[-1].items() if not key.startswith("_")}
        reserve = request.get("max_output_tokens",request.get("max_tokens",request.get("max_completion_tokens",0))) or 0
        if len(json.dumps(request,ensure_ascii=False)) + reserve*4 > expect["last_request_max_envelope_chars"]:
            failures.append("final request did not fit the provider envelope")
    for needle in expect.get("requests_lack", []):
        if needle in sent:
            failures.append(f"a model request contains {needle!r}")
    for needle in expect.get("requests_contain", []):
        if needle not in sent:
            failures.append(f"no model request contains {needle!r}")
    for n, request in enumerate(requests, 1):
        for field in expect.get("absent_request_fields", []):
            value = request
            for key in field.split("."):
                value = value.get(key) if isinstance(value, dict) else None
            if value is not None:
                failures.append(f"request {n} sends {field}")
        items = request.get("input") if isinstance(request.get("input"), list) else []
        if "input_item_types" in expect:
            for item in items:
                if item.get("type") not in expect["input_item_types"]:
                    failures.append(f"request {n} sends an input item of type {item.get('type')!r}")
        if "content_part_types" in expect:
            for item in items:
                for part in item.get("content") if isinstance(item.get("content"), list) else []:
                    if part.get("type") not in expect["content_part_types"]:
                        failures.append(f"request {n} sends a {part.get('type')!r} content part")
    if "max_tool_result_chars" in expect:
        longest = max((len(t) for r in requests for t in tool_messages(r)), default=0)
        if longest > expect["max_tool_result_chars"]:
            failures.append(f"a tool result of {longest} chars reached the model")
    for rel, want in expect.get("files", {}).items():
        path = workspace / rel
        if not path.exists():
            failures.append(f"missing file {rel}")
            continue
        # Byte-exact (no newline translation); the keyword form needs 3.13.
        with path.open(encoding="utf-8", newline="") as fh:
            text = fh.read()
        if isinstance(want, dict):
            for needle in want.get("contains", []):
                if needle not in text:
                    failures.append(f"{rel} lacks {needle!r}")
            for needle in want.get("lacks", []):
                if needle in text:
                    failures.append(f"{rel} still contains {needle!r}")
        elif text != want:
            failures.append(f"{rel} is {text!r}, expected {want!r}")
    for rel in expect.get("absent_files", []):
        if (workspace / rel).exists():
            failures.append(f"{rel} exists but must not")
    if "requests" in expect and len(requests) != expect["requests"]:
        failures.append(f"{len(requests)} model requests, expected {expect['requests']}")
    for rule in expect.get("tool_results", []):
        n = rule["request"]
        if n > len(requests):
            failures.append(f"request {n} never happened")
            continue
        results = tool_messages(requests[n - 1])
        for needle in rule.get("contains", []):
            if not any(needle in r for r in results):
                failures.append(f"request {n} tool results lack {needle!r}: {results!r}"[:400])
        for needle in rule.get("lacks", []):
            if any(needle in r for r in results):
                failures.append(f"request {n} tool results contain forbidden {needle!r}")
        # `last_result` looks only at the newest tool result in the request
        # (the one answering the previous turn's call); earlier results are
        # still in the transcript, so "lacks" would be meaningless over all.
        last = rule.get("last_result")
        if last is not None:
            newest = results[-1] if results else ""
            for needle in last.get("contains", []):
                if needle not in newest:
                    failures.append(f"request {n} newest tool result lacks {needle!r}: {newest!r}"[:400])
            for needle in last.get("lacks", []):
                if needle in newest:
                    failures.append(f"request {n} newest tool result contains {needle!r}")
            if "min_chars" in last and len(newest) < last["min_chars"]:
                failures.append(f"request {n} newest tool result is {len(newest)} chars, expected at least {last['min_chars']}")
    for rule in expect.get("request_contains", []):
        n = rule["request"]
        if n > len(requests):
            failures.append(f"request {n} never happened")
            continue
        body = json.dumps(requests[n - 1], ensure_ascii=False)
        for needle in rule.get("contains", []):
            if needle not in body:
                failures.append(f"request {n} lacks {needle!r}")
        for needle in rule.get("lacks", []):
            if needle in body:
                failures.append(f"request {n} contains {needle!r}")
        for needle in rule.get("count_once", []):
            seen = body.count(needle)
            if seen != 1:
                failures.append(f"request {n} contains {needle!r} {seen} times, expected once")
    return failures


def remove_tree(path):
    """Delete a scenario's temp tree; return a locked path if something holds one."""
    root = Path(path).resolve()
    if root.parent != Path(tempfile.gettempdir()).resolve() or not root.name.startswith("nur-e2e-"):
        raise ValueError(f"refusing to clean non-scenario directory: {root}")

    def remove_readonly(func, name, error):
        target = Path(name)
        if isinstance(error[1], PermissionError) and not target.is_symlink() and target.resolve().is_relative_to(root):
            os.chmod(target, stat.S_IREAD | stat.S_IWRITE)
            func(name)
            return
        raise error[1]

    for _ in range(20):
        try:
            shutil.rmtree(root, onerror=remove_readonly)
            return None
        except FileNotFoundError:
            return None
        except PermissionError as e:
            # Windows: a process still has a file open.
            locked = e.filename
            time.sleep(0.25)
        except OSError as e:
            # Unix: a process still writes into the tree (rmdir finds it refilled).
            if e.errno != errno.ENOTEMPTY:
                raise
            locked = str(root)
            time.sleep(0.25)
    shutil.rmtree(root, ignore_errors=True)
    return locked


def expand_workspace_paths(value, workspace):
    """Use absolute file aliases in black-box sandbox cases."""
    short = str(workspace)
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.GetShortPathNameW.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD]
        kernel.GetShortPathNameW.restype = wintypes.DWORD
        buffer = ctypes.create_unicode_buffer(32768)
        length = kernel.GetShortPathNameW(short, buffer, len(buffer))
        if not length or length >= len(buffer):
            raise OSError(ctypes.get_last_error(), "could not resolve workspace alias")
        short = buffer.value
    aliases = {"{workspace}": workspace.as_posix(), "{workspace_alias}": Path(short).as_posix()}

    def expand(item):
        if isinstance(item, str):
            for token, path in aliases.items():
                item = item.replace(token, path)
            return item
        if isinstance(item, list):
            return [expand(child) for child in item]
        if isinstance(item, dict):
            return {key: expand(child) for key, child in item.items()}
        return item

    return expand(value)


def run_scenario(binary, scenario_path):
    scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
    name = scenario_path.stem
    if scenario.get("windows_only") and os.name != "nt":
        return {"scenario": name, "skipped": "Windows only", "passed": True, "failures": [],
                "model_requests": 0, "seconds": 0}
    if scenario.get("linux_only") and not sys.platform.startswith("linux"):
        return {"scenario": name, "skipped": "Linux only", "passed": True, "failures": [],
                "model_requests": 0, "seconds": 0}
    if scenario.get("requires_bwrap") and not shutil.which("bwrap"):
        return {"scenario": name, "skipped": "bubblewrap unavailable", "passed": True, "failures": [],
                "model_requests": 0, "seconds": 0}
    missing = [b for b in scenario.get("requires_bin", []) if not shutil.which(b)]
    if missing:
        # A real third-party binary the scenario drives (CI may not have it).
        return {"scenario": name, "skipped": f"{', '.join(missing)} not installed", "passed": True,
                "failures": [], "model_requests": 0, "seconds": 0}
    if scenario.get("skip"):
        # An open product decision, recorded as a scenario so it stays visible.
        return {"scenario": name, "skipped": scenario["skip"], "passed": True, "failures": [],
                "model_requests": 0, "seconds": 0}
    out = OUT / name
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    tmp = Path(tempfile.mkdtemp(prefix=f"nur-e2e-{name}-"))
    host_socket = None
    host_datagram = None
    try:
        workspace = tmp / "workspace"
        workspace.mkdir()
        if scenario.get("setup_host_socket"):
            host_socket = socket.socket(socket.AF_UNIX)
            host_socket.bind(str(workspace / "host.sock"))
            host_socket.listen()
            host_socket.setblocking(False)
            host_datagram = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
            host_datagram.bind(str(workspace / "host-dgram.sock"))
            host_datagram.setblocking(False)
        for rel, text in scenario.get("setup_files", {}).items():
            (workspace / rel).parent.mkdir(parents=True, exist_ok=True)
            # newline="" keeps the scenario's line endings byte for byte, so a
            # CRLF fixture really is CRLF on every OS and `files` expectations
            # can assert the ending the tool left behind. (open(), not the
            # write_text keyword: that form needs Python 3.13.)
            with (workspace / rel).open("w", encoding="utf-8", newline="") as fh:
                fh.write(text)
        for rel in scenario.get("setup_executable_files", []):
            path = workspace / rel
            path.chmod(path.stat().st_mode | stat.S_IXUSR)
        for index in range(scenario.get("setup_empty_files", 0)):
            directory = workspace / "generated-fixture"
            directory.mkdir(exist_ok=True)
            (directory / f"file-{index:04}.txt").touch()
        if scenario.get("setup_native_desktop"):
            source = workspace / "desktop_fixture.rs"
            source.write_text('fn main() { println!("fixture:{}:{}", std::env::args().skip(1).collect::<Vec<_>>().join("|"), std::env::var("OPENAI_API_KEY").is_ok()); }', encoding="utf-8")
            output = workspace / "desktop_fixture.exe"
            if scenario.get("setup_native_desktop") == "npm":
                arch = "arm64" if platform.machine().lower() in ("arm64", "aarch64") else "x64"
                output = workspace / "npm" / "node_modules" / "agent-desktop" / "bin" / f"agent-desktop-win32-{arch}.exe"
                output.parent.mkdir(parents=True, exist_ok=True)
            subprocess.run(["rustc", str(source), "-o", str(output)], check=True, capture_output=True, timeout=60)
        script = expand_workspace_paths(scenario["script"], workspace) if scenario.get("workspace_paths") else scenario["script"]
        # `serve_files`: files the fake provider serves under /raw/ (a stand-in
        # for raw.githubusercontent.com and other plain file hosts).
        for rel, text in scenario.get("serve_files", {}).items():
            served = tmp / "raw" / rel
            served.parent.mkdir(parents=True, exist_ok=True)
            with served.open("w", encoding="utf-8", newline="") as fh:
                fh.write(text)
        provider, port, log = start_provider(script, tmp, scenario.get("mcp"))
        env = isolated_env(tmp / "home", port)
        env.update({
            k: v.replace("{port}", str(port))
            .replace("{home}", Path(env["NUR_HOME"]).as_posix())
            .replace("{workspace}", workspace.as_posix())
            .replace("{python}", Path(sys.executable).as_posix())
            .replace("{e2e}", HERE.as_posix())
            for k, v in scenario.get("env", {}).items()
        })
        if scenario.get("setup_native_scanners"):
            bindir = workspace / "scanner-bin"
            bindir.mkdir()
            scanner = bindir / f"trivy{EXE}"
            subprocess.run(["rustc", str(HERE / "fake_secscan.rs"), "-o", str(scanner)], check=True, capture_output=True, timeout=60)
            for scanner_name in ("checkov", "trufflehog"):
                shutil.copy(scanner, bindir / f"{scanner_name}{EXE}")
            for scanner_name in ("trivy", "checkov", "trufflehog"):
                env[f"NUR_SECSCAN_{scanner_name.upper()}_BIN"] = str(bindir / f"{scanner_name}{EXE}")
            env["PATH"] = str(bindir) + os.pathsep + env.get("PATH", "")
        if scenario.get("setup_git"):
            env["GIT_CONFIG_NOSYSTEM"] = "1"
            env["GIT_CONFIG_GLOBAL"] = os.devnull
            git_env = {**env, "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}
            for git_args in (
                ["-c", "init.templateDir=", "init", "-q"],
                ["config", "maintenance.auto", "false"],
                ["config", "gc.auto", "0"],
                ["add", "."],
                ["-c", "user.name=Nur E2E", "-c", "user.email=nur-e2e@example.test", "-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-qm", "fixture"],
            ):
                subprocess.run(["git", *git_args], cwd=workspace, env=git_env, check=True, capture_output=True, timeout=60)
        if scenario.get("setup_worktree_escape"):
            outside = workspace / "outside"
            outside.mkdir()
            with (outside / "sentinel.txt").open("w", encoding="utf-8", newline="") as sentinel:
                sentinel.write("safe\n")
            link = Path(env["NUR_HOME"]) / "worktrees"
            if os.name == "nt":
                subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(outside)], check=True, capture_output=True, timeout=10)
            else:
                link.symlink_to(outside, target_is_directory=True)
        if scenario.get("provider"):
            provider_id = scenario["provider"]
            env["OPENAI_API_KEY"] = "e2e-isolated-key"
            env["ANTHROPIC_API_KEY"] = "e2e-isolated-key"
            config = Path(env["NUR_HOME"]) / "config.toml"
            config.write_text(f'provider="{provider_id}"\nbase_url="http://127.0.0.1:{port}/v1"\nmodel="{scenario.get("model", "e2e-model")}"\n', encoding="utf-8")
        # Files under the scenario's nur home (hooks.toml, config additions).
        # "{home}" and "{workspace}" are replaced with the real paths.
        nur_home = Path(env["NUR_HOME"])
        # Peer-mail scenarios address the current session's inbox, whose
        # directory name is mailbox_id(cwd, NUR_SESSION_ID): the first 12 hex
        # of sha256("cwd\0sid"). nur canonicalizes --cwd before hashing, so
        # resolve the workspace the same way here.
        mailbox_sid = env.get("NUR_SESSION_ID", "")
        mailbox_id = hashlib.sha256(
            (str(workspace.resolve()) + "\0" + mailbox_sid).encode("utf-8")
        ).hexdigest()[:12]
        for rel, text in scenario.get("setup_home_files", {}).items():
            rel = rel.replace("{mailbox_id}", mailbox_id)
            text = text.replace("{home}", nur_home.as_posix()).replace("{workspace}", workspace.as_posix()).replace("{port}",str(port)).replace("{mailbox_id}", mailbox_id)
            (nur_home / rel).parent.mkdir(parents=True, exist_ok=True)
            (nur_home / rel).write_text(text, encoding="utf-8")
        # Most scenarios exercise unrelated tools and may write from bash.
        # Dedicated sandbox scenarios supply their own policy explicitly.
        config_path = nur_home / "config.toml"
        config_text = config_path.read_text(encoding="utf-8") if config_path.exists() else ""
        if "[sandbox]" not in config_text:
            config_path.write_text(config_text + '\n[sandbox]\nmode = "off"\n', encoding="utf-8")
        setup_failures = []
        for command in scenario.get("setup_commands", []):
            # CLI steps a user runs first, e.g. `nur auth login --provider ...`.
            # An object form asserts an expected failure:
            # {"args": [...], "exit_code": 1, "stderr_contains": ["..."]}.
            spec = command if isinstance(command, dict) else {"args": command, "exit_code": 0}
            args = spec["args"]
            done = subprocess.run([str(binary), *args], env=env, cwd=workspace, stdin=subprocess.DEVNULL,
                                  capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60)
            want = spec.get("exit_code", 0)
            if (done.returncode != 0) != (want != 0):
                setup_failures.append(f"setup `nur {' '.join(args)}` exited {done.returncode}, expected {want}: {done.stderr.strip()[:300]}")
            for needle in spec.get("stderr_contains", []):
                if needle not in done.stderr + done.stdout:
                    setup_failures.append(f"setup `nur {' '.join(args)}` output lacks {needle!r}")
            for needle in spec.get("stdout_contains", []):
                if needle not in done.stdout:
                    setup_failures.append(f"setup `nur {' '.join(args)}` stdout lacks {needle!r}")
            for needle in spec.get("stdout_lacks", []):
                if needle in done.stdout:
                    setup_failures.append(f"setup `nur {' '.join(args)}` exposed a forbidden value")
        try:
            # `global_args` go before the subcommand (`-v`), `run_args` after
            # it (`--output-format json`).
            # `cwd` starts nur in a workspace subdirectory (instruction chain).
            start_dir = workspace / scenario["cwd"] if scenario.get("cwd") else workspace
            args = [str(binary), *scenario.get("global_args", []), "--cwd", str(start_dir), "run"]
            mode = scenario.get("mode", "auto")
            args += ["--yes"] if mode == "auto" else ["--mode", mode]
            args += scenario.get("run_args", [])
            args.append(scenario["prompt"])
            started = time.time()
            child = spawn_process(
                args,
                env=env,
                cwd=start_dir,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                stdin=subprocess.DEVNULL,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            try:
                stdout, stderr = child.communicate(timeout=TIMEOUT_SECS)
                result = subprocess.CompletedProcess(args, child.returncode, stdout, stderr)
            except subprocess.TimeoutExpired:
                # The whole tree: a timed-out nur can have children running.
                stop_tree(child)
                stdout, stderr = child.communicate()
                result = subprocess.CompletedProcess(args, -1, stdout or "", (stderr or "") + "\n[timed out]")
            elapsed = time.time() - started
            stop_tree(child)
        finally:
            stop_tree(provider)
        requests = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines() if line]
        save_warm_index(tmp / "home" / ".nur")
        mcp_log = tmp / "mcp.jsonl"
        mcp_requests = [json.loads(line) for line in mcp_log.read_text(encoding="utf-8").splitlines() if line] if mcp_log.exists() else []
        failures = setup_failures + check(scenario, result, workspace, requests, mcp_requests)
        for item in scenario.get("expect", {}).get("worktree_files", []):
            matches = list((nur_home / "worktrees").glob(f"*/{item['worktree']}/{item['path']}"))
            if len(matches) != 1:
                failures.append(f"expected one isolated worktree file {item['worktree']}/{item['path']}, found {len(matches)}")
            elif matches[0].read_text(encoding="utf-8") != item["contents"]:
                failures.append(f"unexpected contents in isolated worktree file {item['worktree']}/{item['path']}")
        if host_socket:
            try:
                connection, _ = host_socket.accept()
                connection.close()
                failures.append("sandbox connected to a host Unix socket")
            except BlockingIOError:
                pass
        if host_datagram:
            try:
                host_datagram.recv(128)
                failures.append("sandbox sent a datagram to a host Unix socket")
            except BlockingIOError:
                pass
        files = sorted(str(p.relative_to(workspace)) for p in workspace.rglob("*") if p.is_file())
        shutil.copy(log, out / "requests.jsonl")
        if mcp_log.exists():
            shutil.copy(mcp_log, out / "mcp_requests.jsonl")
    finally:
        if host_socket:
            host_socket.close()
        if host_datagram:
            host_datagram.close()
        leftover = remove_tree(tmp)
    if leftover:
        # A one-shot run must not leave a process behind holding its home.
        failures.append(f"a process spawned by the run still holds {leftover}")
    (out / "stdout.txt").write_text(result.stdout, encoding="utf-8")
    (out / "stderr.txt").write_text(result.stderr, encoding="utf-8")
    report = {
        "scenario": name,
        "description": scenario.get("description", ""),
        "passed": not failures,
        "failures": failures,
        "exit_code": result.returncode,
        "model_requests": len(requests),
        "workspace_files": files,
        "seconds": round(elapsed, 2),
    }
    (out / "report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return report


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin")
    parser.add_argument("names", nargs="*")
    opts = parser.parse_args()
    binary = find_binary(opts.bin)
    paths = sorted((HERE / "scenarios").glob("*.json"))
    if opts.names:
        unknown = sorted(set(opts.names) - {p.stem for p in paths})
        if unknown:
            parser.error("unknown scenarios: " + ", ".join(unknown))
        paths = [p for p in paths if p.stem in opts.names]
    if not paths:
        parser.error("no scenarios selected")
    OUT.mkdir(parents=True, exist_ok=True)
    # One fresh index per suite run: a copy older than nur's 24h TTL would be
    # ignored, silently putting every scenario back on the cold scan.
    shutil.rmtree(WARM_CACHE, ignore_errors=True)
    reports = [run_scenario(binary, p) for p in paths]
    lines = [
        f"# nur E2E report\n\nbinary: `{binary}`\n",
        "| scenario | result | requests | seconds | notes |",
        "|---|---|---|---|---|",
    ]
    for r in reports:
        notes = "; ".join(r["failures"]).replace("|", "\\|")
        result = "skip" if r.get("skipped") else ("pass" if r["passed"] else "FAIL")
        notes = r.get("skipped") or notes
        lines.append(f"| {r['scenario']} | {result} | {r['model_requests']} | {r['seconds']} | {notes} |")
    (OUT / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    for r in reports:
        if r.get("skipped"):
            print(f"SKIP  {r['scenario']}  ({r['skipped']})")
            continue
        print(f"{'PASS' if r['passed'] else 'FAIL'}  {r['scenario']}")
        for f in r["failures"]:
            print(f"      {f}")
    failed = sum(not r["passed"] for r in reports)
    skipped = sum(bool(r.get("skipped")) for r in reports)
    passed = len(reports) - failed - skipped
    print(f"\n{passed} passed / {failed} failed / {skipped} skipped · artifacts in {OUT}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
