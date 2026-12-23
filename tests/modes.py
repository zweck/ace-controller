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
        updated = api(path, dict(target, mode=switch), "PATCH")
        assert updated["mode"] == switch
        time.sleep(.35)
        assert api(path)["active_message"] == msg["message_id"]
        assert path.split("/")[1] in api("chats/permission-contexts")
        running = next(m for m in api(path + "/messages") if m["id"] == msg["message_id"])
        assert running["status"] == "running" and running["mode"] == mode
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
import json, sys, time
from pathlib import Path
if "--version" in sys.argv:
    print("test")
    exit()
args = sys.argv[1:-1]
prompt = sys.argv[-1]
if "Hold codex" in prompt:
    (Path(__file__).parent / "asked-codex").write_text("1")
    deadline = time.time() + 15
    while not (Path(__file__).parent / "release-codex").exists() and time.time() < deadline:
        time.sleep(.03)
with open(Path(__file__).parent / "argv", "a") as log:
    print(json.dumps(args), file=log)
answer = "Loop finished"
events = {
    "claude": {"type": "result", "result": answer},
    "gemini": {"type": "message", "role": "assistant", "content": answer},
    "opencode": {"type": "text", "part": {"text": answer}},
    "codex": {"type": "item.completed", "item": {"type": "agent_message", "text": answer}},
}
print(json.dumps(events.get(Path(sys.argv[0]).name, answer)))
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
        assert builtin["suggested_mode"] == "full-access" and "full-access" in builtin["modes"]
        assert "full-access" not in named["modes"] and named["suggested_mode"] == "auto"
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

        # Switching provider, model or mode while a subagent is running locks the
        # active subagent (including its permissions and completion check) to its
        # starting settings and applies the new settings to subsequent turns.
        agy_start = dict(provider="antigravity", model="gemini-4-neon-xhigh", mode="full-access")
        codex_next = dict(provider="codex", model="fixture", mode="read-only")
        agy_next = dict(provider="antigravity", model="gemini-4-carbon-medium", mode="default")
        hold_path = "chats/" + api("chats", dict(agy_start, completion_check=True))["id"]
        for name in ("asked-hold", "release-hold"):
            (root / name).unlink(missing_ok=True)
        held = send(hold_path, agy_start, "Mode probe hold")
        wait((root / "asked-hold").exists)
        assert api(hold_path, codex_next, "PATCH")["provider"] == "codex"
        side = send(hold_path, codex_next, "Parallel turn", task=False)
        side_msg = wait(lambda: next(m for m in api(hold_path + "/messages") if m["id"] == side["message_id"]),
                        lambda m: m["status"] != "running")
        assert side_msg["status"] == "completed" and side_msg["provider"] == "codex" and side_msg["mode"] == "read-only"
        assert api(hold_path, agy_next, "PATCH")["model"] == "gemini-4-carbon-medium"
        (root / "release-hold").write_text("go")
        final_msgs = wait(lambda: api(hold_path + "/messages"),
                          lambda ms: any(m["role"] == "check" and m["status"] == "completed" for m in ms))
        held_msg = next(m for m in final_msgs if m["id"] == held["message_id"])
        check_msg = next(m for m in final_msgs if m["role"] == "check")
        assert held_msg["status"] == "completed" and "Continued in the same ACP session" in held_msg["text"]
        assert held_msg["provider"] == "antigravity" and held_msg["model"] == "gemini-4-neon-xhigh" and held_msg["mode"] == "full-access"
        assert check_msg["text"].strip() == "Checked gemini-4-neon xhigh"
        assert check_msg["provider"] == "antigravity" and check_msg["model"] == "gemini-4-neon-xhigh" and check_msg["mode"] == "full-access"
        assert api(hold_path)["model"] == "gemini-4-carbon-medium" and api(hold_path)["mode"] == "default"

        # Switching a chat with a pending Ask subagent to Full access does not elevate
        # the running subagent, while a new turn uses Full access immediately.
        ask_target = dict(provider="antigravity", mode="default")
        ask_path = chat(ask_target)
        (root / "asked-ordinary").unlink(missing_ok=True)
        ask_msg = send(ask_path, ask_target, "Mode probe ordinary")
        wait((root / "asked-ordinary").exists)
        assert api(ask_path, full, "PATCH")["mode"] == "full-access"
        # An adjustment matching the running Ask task must still be rejected under mismatched settings,
        # while a new task runs immediately under Full access without elevating the Ask subagent.
        api(ask_path + "/messages", dict(full, text="Mode probe read", task_id=ask_msg["task_id"],
                                         new_task=False, request_id=str(uuid4())), reject=True)
        fast_full = send(ask_path, full, "Mode probe read", task=True)
        fast_msg = wait(lambda: next(m for m in api(ask_path + "/messages") if m["id"] == fast_full["message_id"]),
                        lambda m: m["status"] != "running")
        assert fast_msg["status"] == "completed" and fast_msg["mode"] == "full-access"
        still_ask = next(m for m in api(ask_path + "/messages") if m["id"] == ask_msg["message_id"])
        assert still_ask["status"] == "running" and still_ask["mode"] == "default"
        assert ask_path.split("/")[1] in api("chats/permission-contexts")
        api(ask_path + "/stop", dict(message_id=ask_msg["message_id"], active_only=True))
        wait(lambda: not api(ask_path)["active_messages"])

        # Switching from a running Codex subagent to Antigravity Full access works too.
        codex_path = chat(codex_next)
        for name in ("asked-codex", "release-codex"):
            (root / name).unlink(missing_ok=True)
        codex_msg = send(codex_path, codex_next, "Hold codex")
        wait((root / "asked-codex").exists)
        assert api(codex_path, full, "PATCH")["mode"] == "full-access"
        agy_side = send(codex_path, full, "Mode probe read", task=False)
        agy_side_msg = wait(lambda: next(m for m in api(codex_path + "/messages") if m["id"] == agy_side["message_id"]),
                            lambda m: m["status"] != "running")
        assert agy_side_msg["status"] == "completed" and agy_side_msg["provider"] == "antigravity"
        (root / "release-codex").write_text("go")
        codex_done = wait(lambda: next(m for m in api(codex_path + "/messages") if m["id"] == codex_msg["message_id"]),
                          lambda m: m["status"] != "running")
        assert codex_done["status"] == "completed" and codex_done["provider"] == "codex" and codex_done["mode"] == "read-only"
        assert api(codex_path)["provider"] == "antigravity" and api(codex_path)["mode"] == "full-access"
        print("PASS switching model/provider/mode during running subagents locks active tasks and applies to new turns")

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
        attached = chat(full, subagent_target=dict(provider="claude_code", mode="default"))
        plan = dict(chat_id=attached.split("/")[1], prompt="Inspect files", delay_seconds=3600)
        api("schedules", dict(plan, run_target=dict(current, mode="not-a-mode")), reject=True)
        job = api("schedules", dict(plan, run_target=current))
        schedule = "schedules/" + job["id"]
        summary = next(item for item in api("schedules") if item["id"] == job["id"])
        assert summary["chat_subagent_target"]["provider"] == "claude_code"
        # A timing-only edit from a client unaware of run_target preserves the override.
        updated = api(schedule + "?revision=1", dict(plan, delay_seconds=1), "PUT")
        assert updated["run_target"] == current and updated["target"]["provider"] == "antigravity"
        runs = wait(lambda: api(schedule + "/runs"), lambda rows: rows and rows[0]["status"] != "running")
        assert runs[0]["status"] == "completed" and not runs[0]["manual"], runs
        reply = api(attached + "/messages")[-1]
        assert reply["task_id"] and all(reply[key] == value for key, value in current.items())
        assert api(attached)["subagent_target"]["provider"] == "claude_code"
        assert api(attached)["provider"] == "antigravity"
        api("catalog", dict(provider="codex", enabled=False), "PATCH")
        revision = str(api(schedule)["revision"])
        api(schedule + "/runs?revision=" + revision, {}, reject=True)
        reset = api(schedule + "?revision=" + revision, dict(plan, run_target=None), "PUT")
        assert "run_target" not in reset
        api("catalog", dict(provider="codex", enabled=True), "PATCH")
        print("PASS schedule agent overrides, timing-only edits, disabled provider rejection and reset")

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
            config = dict(methodology="plan_execute_review", iteration_timeout_minutes=30)
            loop = api(path + "/loop/start", dict(goal="Inspect files", config=config))["loop"]
            assert loop["config"]["iteration_timeout_minutes"] == 30
            loop_result(loop)
            args = json.loads(argv.read_text().splitlines()[-1])
            assert all(flag in args for flag in flags) and "--yes-always" not in args, args
        print("PASS chat loops pass explicit settings to six providers including a custom launcher")

        # Resume an actual paused run, preserving its original settings across restart.
        for name in ("asked-codex", "release-codex"):
            (root / name).unlink(missing_ok=True)
        loop = api(path + "/loop/start", dict(goal="Hold codex", config=dict(config, iteration_timeout_minutes=None)))["loop"]
        wait((root / "asked-codex").exists)
        timeout_path = "loops/" + loop["id"] + "/iteration-timeout"
        limit = dict(iteration_timeout_minutes=30)
        api(timeout_path, limit, "PUT", reject=True)
        assert api("loops/" + loop["id"] + "/pause", {})["status"] == "paused"
        paused = api(timeout_path, limit, "PUT")
        assert paused["config"] == dict(loop["config"], **limit)
        assert paused["status"] == "paused" and paused["iteration"] == 1
        assert api(path)["loop_config"].get("iteration_timeout_minutes") is None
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
        paused = loop_result(loop, "paused")
        assert paused["config"]["iteration_timeout_minutes"] == 30
        assert argv.read_text() == before
        (root / "release-codex").touch()
        api("catalog", dict(provider="codex", enabled=True), "PATCH")
        api(resume, {})
        resumed = loop_result(loop)
        assert resumed["config"]["iteration_timeout_minutes"] == 30
        assert json.loads(argv.read_text().splitlines()[-1]) == args
        print("PASS disabled provider pauses before execution and resume restores mode and timeout after restart")

        command = [binary, "--url", url.removesuffix("/api/"), "loop", "Check CLI timeout",
                   "--provider", "conductor", "--iteration-timeout-minutes"]
        for minutes in ("0", "121", "2.5"):
            rejected = subprocess.run([*command, minutes], env=env, cwd=root, capture_output=True)
            assert rejected.returncode == 2 and b"--iteration-timeout-minutes" in rejected.stderr
        output = subprocess.check_output([*command, "30"], env=env, cwd=root, text=True)
        started = json.loads(output.removeprefix("Started perpetual loop: "))
        assert started["config"]["iteration_timeout_minutes"] == 30
        api("loops/" + started["id"] + "/stop", {})
        print("PASS CLI iteration timeout validation and launch")
    finally:
        host.terminate()
        host.wait(timeout=5)
