"""End-to-end permission checks on a temporary host using only fixture providers."""
import json
import os
from pathlib import Path
import socket
import subprocess
from tempfile import TemporaryDirectory
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen
from uuid import uuid4

binary = Path(os.environ.get("ACE_TEST_BIN", "target/release-min/ace")).resolve()
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = str(sock.getsockname()[1])
url = f"http://127.0.0.1:{port}/api/"


def api(path, data=None, method=None, reject=False):
    body = None if data is None else json.dumps(data).encode()
    req = Request(url + path, data=body, method=method, headers={"Content-Type": "application/json"})
    try:
        with urlopen(req, timeout=5) as r:
            assert not reject, path
            return json.loads(r.read() or b"null")
    except HTTPError as e:
        if reject and e.code in (400, 409):
            return
        raise AssertionError((path, e.read())) from e


def wait(read, check=bool):
    for _ in range(160):
        value = read()
        if check(value):
            return value
        time.sleep(.06)
    raise AssertionError(value)


def start():
    proc = subprocess.Popen([binary, "daemon", "--host", "127.0.0.1", "--port", port,
                             "--workspace", root, "--no-qr"], env=env, stdout=subprocess.DEVNULL)
    for _ in range(100):
        assert proc.poll() is None
        try:
            api("health")
            return proc
        except URLError:
            time.sleep(.05)
    proc.terminate()
    raise TimeoutError("Host startup")


def chat(target, **kw):
    return "chats/" + api("chats", dict(target, completion_check=False, **kw))["id"]


def send(path, target, text, task=True):
    return api(path + "/messages", dict(target, text=text, new_task=task, request_id=str(uuid4())))


def loop_result(loop, status="completed"):
    path = "loops/" + loop["id"]
    item = wait(lambda: next(x for x in api("loops") if x["id"] == loop["id"]),
                lambda x: x["status"] != "running")
    assert item["status"] == status, item
    if status == "completed":
        assert api(path + "/iterations")[0]["passed"], item
    return item


def probe(kind, mode="full-access", task=True, pending=False, failed=False):
    target = dict(provider="antigravity", mode=mode)
    path = chat(target, assumed_intent={"enabled": True, "timeout_minutes": 1})
    marker = root / ("asked-" + kind)
    marker.unlink(missing_ok=True)
    msg = send(path, target, "Mode probe " + kind, task)
    if pending:
        wait(marker.exists)
        time.sleep(.35)
        assert api(path)["active_message"] == msg["message_id"]
        switch = "default" if mode == "full-access" else "full-access"
        api(path, dict(target, mode=switch), "PATCH", reject=True)
        api(path + "/stop", dict(message_id=msg["message_id"], active_only=True))
        return
    response = wait(lambda: api(path + "/messages")[-1], lambda r: r["status"] != "running")
    assert response["status"] == ("failed" if failed else "completed"), response
    if not failed:
        assert ("Native Auto verified" if kind == "native" else "Continued in the same ACP session") in response["text"]
    elif kind == "mismatch":
        assert "single file target" in response["error"], response
    elif kind in ("duplicate", "persistent"):
        assert "unique Allow once" in response["error"], response
    assert "echo fixture" not in json.dumps(response)
    assert "tool-link" not in json.dumps(response) and "tool-target" not in json.dumps(response)


with TemporaryDirectory() as folder:
    root = Path(folder)
    home = root / "home"
    home.mkdir()
    env = dict(os.environ, HOME=folder, PATH=folder + ":" + os.environ["PATH"], ACE_HOME=str(home),
               ACE_NO_VOICE_DISCOVERY="1", ACE_NO_DESKTOP_NOTIFY="1", ACE_ASSUMED_INTENT_UNIT_SECS="1")
    for key in ["ACE_CONTEXT_ID", "ACE_TASK_ID", "ACE_URL", "ACE_INTERNET", "ACE_INTERNET_BIND"]:
        env.pop(key, None)
    (root / "agy").write_bytes(Path("tests/agy.cjs").read_bytes())
    (root / "agy").chmod(0o755)
    (root / "codex").write_text('''#!/usr/bin/env python3
import json, sys
from pathlib import Path
if "--version" in sys.argv:
    print("test")
    exit()
args = sys.argv[1:-1]
with open(Path(__file__).parent / "argv", "a") as log:
    print(json.dumps(args), file=log)
print(json.dumps({"type":"item.completed","item":{"type":"agent_message","text":"Loop finished"}}))
''')
    (root / "codex").chmod(0o755)
    for name in ("aider", "claude", "gemini", "opencode"):
        (root / name).symlink_to("codex")
    launchers = {
        "test": dict(provider="custom", label="Fixture", command=["codex", "fixture"],
                     mode_flag="--policy", modes=["audit"]),
        "agy-alias": dict(provider="antigravity", label="Named", command=["agy"]),
    }
    (home / "providers.json").write_text(json.dumps(launchers))
    host = start()
    try:
        agents = api("catalog")["agents"]
        builtin, named = sorted((a for a in agents if a["provider"] == "antigravity"),
                                key=lambda a: bool(a.get("launcher")))
        assert builtin["suggested_mode"] == "accept-edits" and "full-access" in builtin["modes"]
        assert "full-access" not in named["modes"]
        full = dict(provider="antigravity", mode="full-access")
        for target in (dict(full, launcher="agy-alias"), dict(full, provider="codex")):
            api("chats", target, reject=True)
        probe("read", task=False)
        probe("command")
        (root / "tool-target").touch()
        (root / "other-tool").touch()
        (root / "tool-link").symlink_to("tool-target")
        probe("symlink")
        probe("mismatch", failed=True)
        probe("symlink", "default", pending=True)
        print("PASS symlink read in Full access, review in Ask and rejection of a conflicting path")
        probe("native", "native-auto")
        for kind in ("escape", "persistent", "duplicate"):
            probe(kind, failed=True)
        probe("drift", pending=True)
        probe("ordinary", "default", pending=True)
        settings = root / ".gemini/antigravity-cli/settings.json"
        settings.parent.mkdir(parents=True)
        rules = '{"toolPermission":"request-review"}'
        settings.write_text(rules)
        probe("policy", pending=True)
        probe("symlink", pending=True)
        assert settings.read_text() == rules
        settings.unlink()
        print("PASS explicit Full access, native Auto, main chat and subagent, host policy, mode drift and refused options")

        original = dict(provider="antigravity", mode="plan")
        timed = chat(original, assumed_intent={"enabled": True, "timeout_minutes": 1})
        send(timed, original, "Choose report layout")
        wait(lambda: api(timed).get("pending_clarification"))
        api(timed, full, "PATCH")
        wait(lambda: not api(timed).get("pending_clarification"))
        assert len(api(timed + "/messages")) == 2
        print("PASS changing policy cannot elevate an earlier Assumed Intent continuation")

        path = chat(full)
        for fields in [dict(chat_id=path.split("/")[1]), dict(kind="fresh", target=full,
                       workspace_id=api("workspaces")["items"][0]["id"])]:
            job = api("schedules", dict(fields, delay_seconds=3600, run_now=True,
                                       name="Policy test", prompt="Mode probe scheduled"))
            assert job["target"]["mode"] == "full-access"
            runs = wait(lambda: api("schedules/" + job["id"] + "/runs"),
                        lambda rows: rows and rows[0]["status"] != "running")
            assert runs[0]["status"] == "completed", runs
        print("PASS fresh schedules and scheduled subagents keep Full access")

        current = dict(provider="codex", mode="read-only", model="fixture", effort="high")
        api(path + "/loop/start", dict(target=current, goal="Wrong target"), reject=True)
        loop = api(path + "/loop/start", dict(goal="Mode probe loop"))["loop"]
        loop_result(loop)
        assert loop["config"]["mode"] == "full-access"
        saved = api("loop-configs", loop["config"])
        independent = api("loop-configs/" + saved["id"] + "/run?revision=1", {"goal":"Mode probe standalone"})
        loop_result(independent)
        session = api("agents", dict(full, workspace_path=folder, prompt="Mode probe agent", isolate_worktree=False))
        wait(lambda: next(s for s in api("agents") if s["id"] == session["id"]),
             lambda s: s["status"] == "completed" and s["mode"] == "full-access")
        print("PASS Full access in chat loops, standalone loops and independent agents")
        argv = root / "argv"
        for target, flags in [
            (dict(provider="aider", mode="ask"), ["--chat-mode", "ask"]),
            (dict(provider="claude_code", mode="default"), ["--permission-mode", "default"]),
            (dict(provider="gemini_cli", mode="plan"), ["--approval-mode", "plan"]),
            (dict(provider="open_code", mode="plan"), ["--agent", "plan"]),
            (dict(provider="custom", launcher="test", mode="audit"), ["fixture", "--policy", "audit"]),
            (dict(provider="codex", mode="auto-review"), ["--approve-for-me"]),
            (current, ["--sandbox", "read-only", 'model_reasoning_effort="high"', "--model", "fixture"]),
        ]:
            path = chat(target)
            loop = api(path + "/loop/start", dict(goal="Inspect files"))["loop"]
            loop_result(loop)
            args = json.loads(argv.read_text().splitlines()[-1])
            assert all(flag in args for flag in flags) and "--yes-always" not in args, args
        print("PASS chat loops pass explicit settings to six providers including a custom launcher")

        updated = subprocess.check_output([binary, "--url", url.removesuffix("/api/"), "context", "set",
                                           path.split("/")[1], "--provider", "codex", "--model", "another"], env=env)
        assert json.loads(updated)["mode"] == "read-only"
        api(path, dict(provider="codex", mode="workspace-write"), "PATCH")
        api("catalog", dict(provider="codex", enabled=False), "PATCH")
        before = argv.read_text()
        host.terminate()
        host.wait(timeout=5)
        host = start()
        resume = "loops/" + loop["id"] + "/resume"
        api(resume, {})
        loop_result(loop, "paused")
        assert argv.read_text() == before
        api("catalog", dict(provider="codex", enabled=True), "PATCH")
        api(resume, {})
        loop_result(loop)
        assert json.loads(argv.read_text().splitlines()[-1]) == args
        print("PASS disabled provider pauses before execution and resume restores original read-only settings after restart")
    finally:
        host.terminate()
        host.wait(timeout=5)
