"""Exercise the bundled skill and CLI against an isolated host. No model calls."""
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen
from uuid import uuid4

binary = str(Path(os.environ.get("ACE_TEST_BIN", "target/release-min/ace")).resolve())
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = str(sock.getsockname()[1])

fixture = r'''#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys, time
if "--version" in sys.argv:
    print("fixture")
    exit()
env = os.environ
scratch = json.loads(subprocess.check_output([env["ACE_CLI"],"workspace","scratch"]))
if not os.path.samefile(scratch["path"],"."):
    assert pathlib.Path("isolation-marker").is_file()
    assert pathlib.Path(".git").is_file()
    pathlib.Path("local-run").write_text("only here")
assert env["ACE_URL"].endswith(":" + env["TEST_PORT"])
live = sys.argv[1] == "app-server"
if live:
    def receive(method):
        obj = json.loads(input())
        assert obj["method"] == method
        return obj.get("params") or {}
    def reply(id, **result):
        print(json.dumps(dict(id=id, result=result)),flush=True)
    def gate(name):
        pathlib.Path(name + ".ready").touch()
        for _ in range(500):
            if pathlib.Path(name + ".release").exists():
                return
            time.sleep(.02)
        raise TimeoutError(name)
    receive("initialize")
    reply(1)
    receive("initialized")
    options=receive("thread/start")
    auto = options["approvalPolicy"] == "on-request"
    full = options["sandbox"] == "danger-full-access"
    if full:
        assert options["approvalPolicy"] == "never"
    else:
        assert options["sandbox"] == "workspace-write"
    assert options["approvalsReviewer"] == ("auto_review" if auto else "user")
    applied = "dangerFullAccess" if full and not pathlib.Path("refuse-full").exists() else "workspaceWrite"
    reply(2,thread={"id":"test"},sandbox={"type":applied},
          approvalPolicy=options["approvalPolicy"],approvalsReviewer=options["approvalsReviewer"])
    turn=receive("turn/start")
    prompt = turn["input"][0]["text"]
    if prompt.endswith("Check workspace sandbox"):
        assert not full and not auto
    elif prompt.endswith("Check full access"):
        assert full
    elif not auto:
        assert full
    if prompt.endswith("draw a badge"):
        gate("starting")
    if prompt.endswith("hold at startup"):
        gate("stop")
    reply(3,turn={"id":"live"})
else:
    prompt = sys.argv[-1]
if "ACE completion check:" in prompt:
    assert "ACE_TASK_ID" in env
    assert "ACE completion reviewer" in prompt
    assert "You are the ACE task subagent" not in prompt
elif "ACE_TASK_ID" in env:
    assert env["ACE_TASK_ID"] != env["ACE_CONTEXT_ID"]
    assert "You are the ACE task subagent" in prompt
else:
    assert "You are the main ACE chat" in prompt
    assert "90 seconds" in prompt and "questions and commands" in prompt
if prompt.endswith("spoken follow up"):
    assert "[ACE dictation]" in prompt
    assert "Resume work" in prompt and "One response" not in prompt
if prompt.endswith("fail"):
    sys.exit(1)
if prompt.endswith("pause"):
    time.sleep(60)
if "ACE completion check:" in prompt:
    assert "Not done" in prompt and "continue the remaining authorized work" in prompt
    with open("work.txt","a") as f: f.write(env["ACE_CONTEXT_ID"])
    answer = "Completed remaining work"
else:
    answer = "Not done"
if prompt.endswith(("Resume work", "Why does the overnight build stall?")) and "ACE_TASK_ID" not in env:
    import re
    answer = re.search(r"\[\[ACE_DELEGATE_[a-f0-9]+\]\]", prompt)[0]
if prompt.endswith("Sort contacts. Audit logs."):
    import re
    assert "split_before" in prompt
    answer = re.search(r"\[\[ACE_DELEGATE_[a-f0-9]+\]\]", prompt)[0] + '{"split_before":["Audit logs."]}'
if prompt.endswith("Run git status"):
    scheduled = prompt.endswith("[ACE scheduled run] Delayed\nRun git status")
    assert ("ACE_TASK_ID" in env) == scheduled
    answer = "Working tree clean"
if prompt.endswith("Schedule a smoke test"):
    assert "[ACE scheduling]" in prompt and "[ACE tools]" in prompt
    def ace(*args):
        return json.loads(subprocess.check_output([env["ACE_CLI"], *args]))
    assert ace("inspect")["context_id"] == env["ACE_CONTEXT_ID"]
    assert any(a["context_id"] == env["ACE_CONTEXT_ID"] for a in ace("activity"))
    assert ace("memory", "list")[0]["lesson"] == "Use the fixture"
    job = json.loads(subprocess.check_output([env["ACE_CLI"], "schedule", "create",
                    "--in", "2s", "--name", "Delayed", "Run git status"]))
    assert job["chat_id"] == env["ACE_CONTEXT_ID"]
    answer = job["id"]
if live:
    if answer.startswith("[[ACE_DELEGATE_"):
        for delta in (" " * 150, answer[:2], answer[2:8], answer[8:]):
            print(json.dumps({"method":"item/agentMessage/delta","params":{
                "threadId":"test","turnId":"live","itemId":"msg","delta":delta}}),flush=True)
        answer = " " * 150 + answer
    if prompt.endswith("build the menu"):
        assert auto
        steer=receive("turn/steer")
        assert steer["expectedTurnId"]=="live" and steer["threadId"]=="test"
        assert steer["input"][0]["text"].endswith("make it blue") and "[ACE dictation]" in steer["input"][0]["text"]
        reply(4,turnId="live")
        answer="Steered"
    elif prompt.endswith("draw a badge"):
        first=receive("turn/steer")["input"][0]["text"]
        assert first.count("use teal")==1 and first.count("round the corners")==1
        assert first.index("use teal") < first.index("round the corners")
        assert first.count("[ACE dictation]")==1
        gate("ack")
        reply(4,turnId="live")
        second=receive("turn/steer")["input"][0]["text"]
        assert "use teal" not in second and "round the corners" not in second
        assert second.index("lighter text") < second.index("bold label")
        assert "[ACE dictation]" not in second
        reply(5,turnId="live")
        answer="Applied both changes"
    elif prompt.endswith("prepare a banner"):
        receive("turn/steer")
        gate("ending")
        # Finish before acknowledging the first update.
    elif prompt.endswith("align right"):
        assert "interrupted task" in prompt and "[ACE dictation]" in prompt
        for change in ("prepare a banner","widen the border","align right"):
            assert prompt.count(change)==1
        answer="Resumed once"
    print(json.dumps({"method":"item/completed","params":{"threadId":"test","turnId":"live","item":{"type":"agentMessage","id":"msg","text":answer}}}))
    print(json.dumps({"method":"turn/completed","params":{"threadId":"test","turn":{"id":"live","status":"completed"}}}),flush=True)
else:
    print(json.dumps({"type":"item.completed","item":{"type":"agent_message","text":answer}}))
'''


def call(*args, stdin=None, reject=False):
    res = subprocess.run([binary, *map(str, args)], env=env, capture_output=True,
                         text=True, input=stdin, timeout=15)
    if reject:
        assert res.returncode != 0, args
        return res.stderr
    assert res.returncode == 0, (args, res.stderr)
    return json.loads(res.stdout)


def start():
    server = subprocess.Popen([binary, "daemon", "--port", port, "--no-qr",
                               "--workspace", str(root)], env=env,
                              stdout=subprocess.DEVNULL)
    for _ in range(100):
        assert server.poll() is None
        try:
            with socket.create_connection(("127.0.0.1", int(port)), timeout=.2):
                return server
        except OSError:
            time.sleep(.05)
    server.terminate()
    raise TimeoutError("daemon startup")


with tempfile.TemporaryDirectory() as d:
    root = Path(d).resolve()
    home = root / "config"
    env = dict(os.environ, ACE_HOME=str(home), PATH=d + ":" + os.environ["PATH"],
               ACE_URL=f"http://127.0.0.1:{port}", TEST_PORT=port)
    # A test invoked by an ACE worker must not inherit its real context.
    env.pop("ACE_CONTEXT_ID", None)
    env.pop("ACE_TASK_ID", None)
    exe = root / "codex"
    exe.write_text(fixture)
    exe.chmod(0o755)
    (root / "agy").write_bytes(Path("tests/agy.cjs").read_bytes())
    (root / "agy").chmod(0o755)
    skill = Path(call("skill", "--install", root)["skill"])
    assert skill.read_text() == Path("skills/ace-controller/SKILL.md").read_text()
    call("skill", "--install", root)
    skill.write_text("local changes")
    assert "different skill" in call("skill", "--install", root, reject=True)
    assert skill.read_text() == "local changes"
    manifest = call("tools")["tools"]
    tools = {t["command"]: t for t in manifest}
    assert len(tools) == len(manifest) and all(t["usage"].startswith("ace ") for t in manifest)
    assert tools["activity"]["read_only"] and tools["context messages"]["read_only"]
    assert not tools["context rename"]["read_only"]
    assert not tools["context archive"]["read_only"] and not tools["context restore"]["read_only"]
    assert not tools["schedule create"]["read_only"] and not tools["voice set"]["read_only"]
    assert not any(k.startswith(("provider", "pair", "daemon")) for k in tools)
    server = start()
    try:
        scratch = call("workspace", "scratch")
        folder = home / "scratch"
        assert scratch["path"] == str(folder) and scratch["pinned"] and not scratch["archived"]
        for key, val in [("name", "other"), ("archived", "true"), ("pinned", "false")]:
            assert "permanent" in call("workspace", "edit", scratch["id"], "--"+key, val, reject=True)
        other = root / "other & #demo"
        other.mkdir()
        wid = call("workspace", "create", other, "--name", "Demo")["id"]
        assert call("workspace", "edit", wid, "--pinned", "true")["pinned"]
        assert call("inspect")["health"]["status"] == "ok" and call("activity") == []
        entry = call("memory", "add", "--workspace", wid, "--title", "Checks",
                     "--category", "architecture", stdin="A separate workspace")
        assert call("memory", "list", "--workspace", wid) == [entry]
        assert call("memory", "list", "--workspace", "scratch") == []
        call("memory", "add", "--workspace", "scratch", "--title", "Smoke test",
             "--category", "verified_pattern", "Use the fixture")
        assert not call("memory", "list")
        voice = call("voice", "show")
        assert voice["speaker"] == "bf_emma" and voice["engine"] == "kokoro" and "tts_endpoint" not in voice
        assert "bf_emma" in call("voice", "list")["voices"]
        call("voice", "set", "--speed", 5, reject=True)
        call("voice", "set", "--speaker", "unknown", reject=True)
        assert call("voice", "set", "--speed", 1.2) == dict(voice, speed=1.2)
        assert call("loops", "configs") == [] and call("loops", "list") == []
        cfg = dict(name="CLI test", goal="Saved goal", workspace_path=str(other), provider="conductor",
                   methodology="ralph_perpetual", verify_command=None, infinite=True, max_iterations=None,
                   breaker_threshold=3, context_hygiene_pct=80, adversarial_review=False,
                   cooldown_secs=10, isolate_worktree=False)
        with urlopen(Request(env["ACE_URL"] + "/api/loop-configs", data=json.dumps(cfg).encode(),
                             headers={"Content-Type": "application/json"}), timeout=5) as resp:
            saved = json.load(resp)
        assert call("loops", "configs") == [saved]
        launch = ("loops", "run", saved["id"], "--goal", "Test goal", "--revision")
        call(*launch, saved["revision"] + 1, reject=True)
        run = call(*launch, saved["revision"])
        assert run["config"]["goal"] == "Test goal"
        for action, status in [("pause","paused"), ("resume","running"), ("stop","stopped")]:
            assert call("loops", action, run["id"])["status"] == status
        assert isinstance(call("loops", "iterations", run["id"]), list)
        print("PASS agent tool discovery, scoped memory, voice and loop commands")
        stream_cfg = dict(cfg, name="Streamed loop", provider="antigravity", verify_command="true",
                          infinite=False, max_iterations=3, breaker_threshold=1)
        with urlopen(Request(env["ACE_URL"] + "/api/loop-configs", data=json.dumps(stream_cfg).encode(),
                             headers={"Content-Type": "application/json"}), timeout=5) as resp:
            stream = json.load(resp)
        for goal, expected in [("Successful edit", "completed"), ("Blocked edit", "tripped_breaker")]:
            run_id = call("loops", "run", stream["id"], "--goal", goal, "--revision", stream["revision"])["id"]
            for _ in range(100):
                loop = next(item for item in call("loops", "list") if item["id"] == run_id)
                if loop["status"] != "running":
                    break
                time.sleep(.05)
            assert loop["status"] == expected, loop
            iteration, = call("loops", "iterations", run_id)
            assert iteration["passed"] == (expected == "completed")
            summary = iteration["summary"]
            assert "private" not in summary and "Verify `true` passed" in summary
            if iteration["passed"]:
                assert "Finished editing" in summary and "step_update" not in summary
            else:
                assert "blocked a terminal command" in summary and "Agent execution failed" in loop["handoff_digest"]
        print("PASS streamed Antigravity loop, final response and failure despite passing verification")
        assert call("catalog", "--models", "codex")["models"] is not None
        t = call("thread", "create", "--provider", "chatgpt", "--workspace", "scratch",
                 "--title", "Test notes", "--thinking", "high")
        cid = t["id"]
        assert t["provider"] == "codex" and t["mode"] == "danger-full-access" and t["completion_check"]
        assert len(call("context", "list", "--workspace", "scratch")) == 1
        assert call("context", "list", "--workspace", wid) == []
        assert call("context", "list", "--workspace", "default") == []
        request = uuid4()
        for _ in range(2):
            turn = call("context", "send", cid, "--request-id", request, "--wait", stdin="Resume work")
            assert [m["role"] for m in turn["messages"]] == ["user", "assistant", "check"], turn
            assert turn["messages"][-1]["text"] == "Completed remaining work", turn
        assert (folder / "work.txt").read_text() == cid
        quick = call("context", "send", cid, "Run git status", "--wait")
        assert "task_id" not in quick and len(quick["messages"]) == 2
        assert quick["messages"][-1]["text"] == "Working tree clean"
        fast = call("context", "send", cid, "Implement and test offline search", "--wait")
        assert fast["task_id"] and [m["role"] for m in fast["messages"]] == ["user", "assistant", "check"]
        assert fast["messages"][-1]["text"] == "Completed remaining work"
        assert (folder / "work.txt").read_text() == cid * 2
        call("context", "set", cid, "--mode", "dontAsk")
        sandboxed = call("context", "send", cid, "Check workspace sandbox", "--wait")
        assert sandboxed["messages"][-1]["status"] == "completed"
        call("context", "set", cid, "--mode", "danger-full-access")
        full = call("context", "send", cid, "Check full access", "--wait")
        assert full["messages"][-1]["status"] == "completed"
        (folder / "refuse-full").touch()
        refused = call("context", "send", cid, "Check full access", "--wait")
        assert refused["messages"][-1]["status"] == "failed"
        (folder / "refuse-full").unlink()
        print("PASS Codex defaults to full access, workspace sandbox stays separate, and mismatched sandbox blocks the prompt")
        assert call("context", "set", cid, "--mode", "read-only", "--thinking", "cli").get("effort") is None
        failed = call("context", "send", cid, "fail", "--wait")["messages"]
        assert len(failed) == 2 and failed[-1]["status"] == "failed"
        held = uuid4()
        timeout = call("thread", "send", cid, "pause", "--request-id", held,
                       "--wait", "--timeout", 1, reject=True)
        assert f"Stopped waiting for {held}" in timeout
        message = call("thread", "send", cid, "pause", "--request-id", held)["message_id"]
        active = call("activity")
        assert len(active) == 1 and active[0]["message_id"] == message
        assert active[0]["context_id"] == cid and "subject" not in active[0]
        before = call("thread", "show", cid)
        renamed = call("context", "rename", cid, "  Test notes 📝  ", "--if-title", "Test notes")
        assert renamed == dict(before, title="Test notes 📝")
        assert "renamed elsewhere" in call("thread", "rename", cid, "Stale", "--if-title", "Test notes", reject=True)
        for invalid in ("   ", "x" * 101, "two\nlines"):
            call("context", "rename", cid, invalid, reject=True)
        assert call("context", "list", "--workspace", "scratch")[0] == renamed
        assert "running tasks" in call("context", "archive", cid, reject=True)
        call("context", "stop", cid, "--message-id", message)
        for _ in range(80):
            if not call("context", "show", cid).get("active_message"):
                break
            time.sleep(.05)
        assert call("context", "messages", cid)[-1]["status"] == "stopped"
        stopped = call("thread", "send", cid, "pause", "--request-id", held, "--wait", "--timeout", 0)
        assert stopped["messages"][-1]["status"] == "stopped"
        assert not call("activity")
        archived_ctx = call("context", "archive", cid)
        assert archived_ctx["archived"]
        assert call("context", "show", cid)["archived"]
        assert call("context", "list", "--workspace", "scratch") == []
        assert [c["id"] for c in call("context", "list", "--workspace", "scratch", "--archived")] == [cid]
        assert [c["id"] for c in call("context", "list", "--workspace", "scratch", "--all")] == [cid]
        assert call("workspace", "scratch")["chats"] == 0 and call("workspace", "scratch")["archived_chats"] == 1
        assert len(call("context", "messages", cid)) >= 2
        assert "Restore this context" in call("context", "send", cid, "blocked while archived", reject=True)
        restored_ctx = call("context", "restore", cid)
        assert not restored_ctx["archived"]
        assert [c["id"] for c in call("context", "list", "--workspace", "scratch")] == [cid]
        assert call("context", "list", "--workspace", "scratch", "--archived") == []
        assert call("workspace", "scratch")["chats"] == 1 and call("workspace", "scratch")["archived_chats"] == 0
        call("context", "auto-check", cid, "off")
        server.terminate()
        server.wait(timeout=10)
        server = start()
        saved = call("context", "show", cid)
        assert call("workspace", "scratch")["id"] == scratch["id"]
        assert saved["mode"] == "read-only" and saved["title"] == "Test notes 📝"
        assert not saved["completion_check"] and saved["workspace_path"] == str(folder)
        no_check = call("thread", "send", cid, "One response", "--wait")["messages"]
        assert len(no_check) == 2 and no_check[-1]["status"] == "completed"
        task = turn["task_id"]
        assert "task_id" not in no_check[0]
        handed_off = call("thread", "send", cid, "Why does the overnight build stall?", "--wait")
        assert task != handed_off["task_id"] == handed_off["messages"][0]["task_id"]
        assert handed_off["messages"][1]["text"] == "Not done"
        continued = call("thread", "send", cid, "spoken follow up", "--task", task, "--dictated", "--wait")
        assert continued["task_id"] == task and continued["messages"][0]["dictated"]
        assert continued["messages"][1]["status"] == "completed"
        split_key = str(uuid4())
        for _ in range(2):
            group = call("context", "send", cid, "Sort contacts. Audit logs.", "--request-id", split_key, "--wait")
            assert len(set(group["task_ids"])) == 2 and "task_id" not in group, group
            assert len(group["messages"]) == 3 and all(m["status"] == "completed" for m in group["messages"])
            assert [m["task_scope"] for m in group["messages"][1:]] == ["Sort contacts.", "Audit logs."]
        other_chat = call("context", "create", "--workspace", "scratch", "--provider", "codex")
        assert "not in the current context" in call("thread", "send", other_chat["id"], "wrong task",
                                                    "--task", task, reject=True)
        assert (folder / "work.txt").read_text() == cid * 2
        sid=other_chat["id"]
        call("context", "auto-check", sid, "off")
        call("context", "set", sid, "--mode", "auto-review")
        original=call("thread","send",sid,"build the menu","--new-task")
        sibling=call("thread","send",sid,"make it green","--new-task","--wait")
        assert sibling["task_id"] != original["task_id"]
        assert sibling["messages"][-1]["status"]=="completed"
        correction=call("thread","send",sid,"make it blue","--dictated","--wait")
        assert correction["task_id"]==original["task_id"] and correction["messages"][-1]["text"]=="Steered"
        assert call("context","messages",sid)[1]["status"]=="adjusted"

        def ready(name):
            for _ in range(300):
                if (folder / (name + ".ready")).exists():
                    return
                time.sleep(.02)
            raise TimeoutError(name)

        def adjust(text, *args, **kwargs):
            return call("thread", "send", sid, text, "--task", task, *args, **kwargs)

        # Hold the same turn at startup and then during an acknowledgement.
        # Both bursts should be delivered in order, once each, without a timer.
        task = call("thread", "send", sid, "draw a badge", "--new-task")["task_id"]
        ready("starting")
        first = adjust("use teal", "--dictated")
        assert "64 KiB" in adjust("x"*65536, reject=True)
        adjust("round the corners")
        retry = adjust("use teal", "--dictated", "--request-id", first["request_id"])
        assert retry["message_id"] == first["message_id"]
        (folder / "starting.release").touch()
        ready("ack")
        adjust("lighter text")
        last = adjust("bold label")
        assert call("context", "show", sid)["active_messages"] == [last["message_id"]]
        (folder / "ack.release").touch()
        result = adjust("bold label", "--request-id", last["request_id"], "--wait")
        assert result["messages"][-1]["text"] == "Applied both changes", result
        history = [m for m in call("context", "messages", sid) if m.get("task_id")==task]
        assert [m["status"] for m in history[1::2]] == ["adjusted"]*4 + ["completed"]
        assert [m.get("dictated", False) for m in history[::2]] == [False, True, False, False, False]

        task = call("thread", "send", sid, "prepare a banner", "--new-task")["task_id"]
        adjust("widen the border", "--dictated")
        ready("ending")
        last = adjust("align right")
        (folder / "ending.release").touch()
        result = adjust("align right", "--request-id", last["request_id"], "--wait")
        assert result["messages"][-1]["text"] == "Resumed once", result

        task = call("thread", "send", sid, "hold at startup", "--new-task")["task_id"]
        ready("stop")
        adjust("use orange")
        last = adjust("move down")
        call("thread", "stop", sid, "--message-id", last["message_id"])
        result = adjust("move down", "--request-id", last["request_id"], "--wait")
        assert result["messages"][-1]["status"] == "stopped"
        assert not call("context", "show", sid)["active_messages"]

        custom_exe = root / "custom-provider"
        custom_exe.write_text("""#!/usr/bin/env python3
import os,sys,time
from pathlib import Path
assert os.environ['TEST_TOKEN']=='fixture-secret'
assert sys.argv[1:-1]==['run','--team','--engine','local/expert','--policy','review','--budget','deep','--query'],sys.argv
if sys.argv[-1].endswith('hold'):
    Path('started').touch()
    for _ in range(200):
        if Path('release').exists(): break
        time.sleep(.03)
print("Team answer")
""")
        custom_exe.chmod(0o700)
        config = dict(provider="custom", label="Local agent", command=[str(custom_exe), "run"],
                      env={"TEST_TOKEN": "fixture-secret"}, models=["local/expert"],
                      model_flag="--engine", modes=["review"], mode_flag="--policy",
                      effort_flag="--budget", efforts=["deep"], prompt_flag="--query",
                      swarm_args=["--team"])
        def register(*options, reject=False):
            return call("provider", "add", "lab", *options, stdin=json.dumps(config), reject=reject)

        for invalid in [dict(config, provider="shell"), dict(config, command=[]),
                        dict(config, mode_flag="--invalid option"), dict(config, swarm_args=[""]),
                        dict(config, bogus=123)]:
            call("provider", "validate", "lab", stdin=json.dumps(invalid), reject=True)
        assert not (home / "providers.json").exists()
        assert register()["reloaded"]
        assert (home / "providers.json").stat().st_mode & 0o077 == 0
        assert "already exists" in register(reject=True)
        assert call("provider", "list")[0]["selector"] == "@lab"
        catalog = call("catalog")
        assert "fixture-secret" not in json.dumps(catalog) and str(custom_exe) not in json.dumps(catalog)
        a = next(a for a in catalog["agents"] if a.get("launcher") == "lab")
        assert a["swarm_support"] == "native" and a["efforts"] == ["deep"]
        assert call("catalog", "--models", "@lab")["models"] == ["local/expert"]
        team = call("thread", "create", "--workspace", "scratch", "--provider", "@lab",
                    "--swarm", "on", "--mode", "review", "--thinking", "deep",
                    "--model", "local/expert")
        tid = team["id"]
        assert team["swarm"] and team["launcher"] == "lab"
        call("thread", "set", tid, "--mode", "bad", reject=True)
        result = call("thread", "send", tid, "literal $(touch faked)", "--wait")
        assert result["messages"][-1]["text"].strip() == "Team answer", result
        assert not (folder / "faked").exists()
        assert not call("thread", "set", tid, "--swarm", "off").get("swarm")
        config["swarm_args"] = []
        assert register("--replace")["reloaded"]
        assert "Swarm" in call("thread", "set", tid, "--swarm", "on", reject=True)
        config["swarm_args"] = ["--team"]
        assert register("--replace")["reloaded"]
        call("thread", "set", tid, "--swarm", "on")
        call("thread", "send", tid, "hold")
        for _ in range(100):
            if (folder / "started").exists():
                break
            time.sleep(.04)
        assert (folder / "started").exists()
        assert call("provider", "remove", "lab")["reloaded"]
        (folder / "release").touch()
        for _ in range(100):
            if not call("context", "show", tid).get("active_message"):
                break
            time.sleep(.04)
        last = call("context", "messages", tid)[-1]
        assert last["role"] == "assistant" and last["status"] == "completed"
        assert call("provider", "list") == []
        call("context", "send", tid, "fail", reject=True)
        assert call("context", "set", tid, "--provider", "codex")["provider"] == "codex"
        timed = call("context", "create", "--workspace", "scratch", "--provider", "codex",
                     "--no-auto-check")["id"]
        create = ("schedule", "create", "--context", timed)
        call(*create, "--in", "0m", "invalid", reject=True)
        call(*create, "--cron", "0 99 * * *", "invalid", reject=True)
        call(*create, "--at", "2020-01-01T00:00:00Z", "past", reject=True)
        recurring = call(*create, "--cron", "0 9 * * 1-5", "--timezone", "Europe/London",
                         stdin="Check on weekdays")
        rid = recurring["id"]
        assert recurring["timezone"] == "Europe/London" and recurring["next_run"]
        change = ("schedule", "edit", rid, "--revision", recurring["revision"],
                  "--cron", "0 7 * * 1-5", "--timezone", "Europe/London")
        edited = call(*change, stdin="Check earlier")
        assert edited["id"] == rid and edited["chat_id"] == timed and edited["prompt"] == "Check earlier"
        assert "changed" in call(*change, stdin="Stale change", reject=True)
        assert call("schedule", "pause", rid)["paused"]
        assert not call("schedule", "resume", rid)["paused"]
        assert call("schedule", "delete", rid)["deleted"] == rid
        assert not call("schedule", "list")
        reply = call("context", "send", timed, "Schedule a smoke test", "--wait")
        delayed = reply["messages"][-1]["text"].strip()
        assert call("schedule", "show", delayed)["name"] == "Delayed"
        server.terminate()
        server.wait(timeout=10)
        time.sleep(2)
        server = start()
        for _ in range(70):
            history = call("context", "messages", timed)
            if len(history) >= 4 and history[-1]["status"] == "completed":
                break
            time.sleep(.1)
        assert len(history) == 4 and history[-1]["text"] == "Working tree clean", history
        assert history[-1]["task_id"] and history[-1]["task_id"] == history[-2]["task_id"]
        assert history[-1]["chat_id"] == timed and not history[1].get("task_id")
        assert call("schedule", "show", delayed)["next_run"] is None
        # A second occurrence starts a fresh worker, even with the same name and prompt.
        revision = call("schedule", "show", delayed)["revision"]
        call("schedule", "edit", delayed, "--revision", revision, "--in", "1s",
             "--name", "Delayed", "Run git status")
        for _ in range(70):
            again = call("context", "messages", timed)
            if len(again) >= 6 and again[-1]["status"] == "completed":
                break
            time.sleep(.1)
        assert len(again) == 6 and again[-1]["text"] == "Working tree clean", again
        assert again[-1]["task_id"] and again[-1]["task_id"] != history[-1]["task_id"]
        def await_run(job_id, count):
            for _ in range(80):
                runs = call("schedule", "logs", job_id)
                if len(runs) == count and runs[0]["status"] == "completed":
                    return runs[0]
                time.sleep(.1)
            raise AssertionError(runs)

        assert len(call("schedule", "logs", delayed)) == 2
        fresh = call(*create, "--fresh", "--every", "2h", "--run-now", "--max-runs", "2",
                     "--expires-in", "1d", "--timezone", "Europe/London", "Standalone task")
        assert fresh["chat_id"] is None and fresh["cron"] == "0 */2 * * *"
        one = await_run(fresh["id"], 1)
        assert one["manual"] and one["archived"]
        assert one["chat_id"] != timed
        assert len(call("context", "messages", one["chat_id"])) == 2
        assert not any(c["id"] == one["chat_id"] for c in call("context", "list", "--workspace", "scratch"))
        call("context", "unarchive", one["chat_id"])
        assert any(c["id"] == one["chat_id"] for c in call("context", "list", "--workspace", "scratch"))
        call("context", "archive", one["chat_id"])
        assert not any(c["id"] == one["chat_id"] for c in call("context", "list", "--workspace", "scratch"))
        assert call("schedule", "pause", fresh["id"])["next_run"] == fresh["next_run"]
        assert call("schedule", "run-once", fresh["id"])["paused"]
        two = await_run(fresh["id"], 2)
        assert two["chat_id"] != one["chat_id"]
        exhausted = call("schedule", "show", fresh["id"])
        assert exhausted["next_run"] is None and exhausted["run_count"] == 2
        call("schedule", "run-once", fresh["id"], reject=True)
        def git(*args):
            subprocess.run(["git", "-C", other, *args], check=True, capture_output=True)
        git("init", "-q")
        (other / "isolation-marker").touch()
        git("add", "isolation-marker")
        git("-c", "user.name=ACE", "-c", "user.email=ace@example.com", "-c", "commit.gpgsign=false",
            "commit", "-qm", "Fixture")
        isolated = call("schedule", "create", "--workspace", wid, "--provider", "codex",
                        "--isolate", "--in", "1s", "Check isolated workspace")
        completed = await_run(isolated["id"], 1)
        assert completed["archived"] and not completed["manual"]
        path = Path(call("context", "show", completed["chat_id"])["worktree_path"])
        assert (path / "local-run").is_file() and not (other / "local-run").exists()
        worktree = next(w for w in call("workspace", "list")["items"] if w["path"] == str(path))
        assert worktree["archived_runs_only"] and worktree["chats"] == 0
        expired = call(*create, "--heartbeat", "--every", "5m", "--expires-in", "1s", "Keep watching")
        assert expired["chat_id"] == timed and expired["kind"] == "heartbeat"
        call("schedule", "run-once", expired["id"], reject=True)
        call("schedule", "edit", expired["id"], "--revision", 1, "--every", "5m", "Different task", reject=True)
        call(*create, "--heartbeat", "--in", "1m", "Once", reject=True)
        call(*create, "--every", "7m", "Invalid interval", reject=True)
        print("PASS fresh runs, limits, archiving, isolation from the parent, run logs and manual dispatch")
        blocked = call(*create, "--in", "1s", "Never send")
        call("context", "set", timed, "--mode", "read-only")
        time.sleep(3.2)
        result = call("schedule", "show", blocked["id"])
        assert result["paused"] and result["error"]
        assert call("schedule", "show", expired["id"])["next_run"] is None
        assert len(call("context", "messages", timed)) == 6
        print("PASS scheduled subagent in the parent context, cron controls, restart and settings drift")
    finally:
        server.terminate()
        server.wait(timeout=10)
print("PASS: skill, provider registration, swarm, live reload, permanent Scratch, workspace isolation, contexts, settings, turn retries, combined live corrections, continuation, failure, stop and restart")
