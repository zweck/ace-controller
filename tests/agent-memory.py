"""Linux integration test. Needs a delegated systemd user manager and cgroup v2."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
from urllib.request import Request, urlopen
from uuid import uuid4

binary = Path(os.environ.get("ACE_TEST_BIN", "target/debug/ace")).resolve()
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = str(sock.getsockname()[1])
url = f"http://127.0.0.1:{port}"
target = dict(provider="custom", launcher="local")


def api(path, body=None):
    payload = None if body is None else json.dumps(body).encode()
    req = Request(url + "/api/" + path, data=payload, headers={"Content-Type": "application/json"})
    with urlopen(req, timeout=5) as response:
        return json.loads(response.read() or "null")


def wait(read):
    for _ in range(240):
        assert host.poll() is None
        value = read()
        if value:
            return value
        time.sleep(.05)
    raise TimeoutError(read)


def send(text):
    return api(chat + "/messages", dict(target, text=text, request_id=str(uuid4()), new_task=True))


def reply(turn):
    return wait(lambda: next((m for m in api(chat + "/messages") if
                              m["id"] == turn["message_id"] and m["status"] != "running"), None))


fixture = """#!/usr/bin/python3
from pathlib import Path
import os, subprocess, sys, time
if "--version" in sys.argv:
    sys.exit()
prompt = sys.argv[-1]
if "pressure probe" in prompt:
    Path("launched").write_text(Path("/proc/self/cgroup").read_text())
    print("Healthy")
    sys.exit()
group = Path("/sys/fs/cgroup" + Path("/proc/self/cgroup").read_text().strip().split("::")[1])
assert "ace-worker-" in str(group) and (group/"memory.max").read_text().strip() == str(64*1024*1024)
assert os.environ["GRADLE_OPTS"] == "-Dorg.gradle.daemon.idletimeout=300000"
if "hold sibling" in prompt:
    child = subprocess.Popen([sys.executable, "-c", "import time; x=bytearray(16*1024*1024); time.sleep(45)"],
                             start_new_session=True)
    Path("sibling").write_text(str(group))
    child.wait()
elif "exhaust fixture" in prompt:
    with Path("attempts").open("a") as f:
        f.write("attempt\\n")
    print("rate limit mentioned in partial progress", flush=True)
    subprocess.run([sys.executable, "-c", "x=bytearray(96*1024*1024)"], check=True)
else:
    print("Healthy")
"""

with tempfile.TemporaryDirectory(prefix="ace-agent-memory-") as folder:
    root = Path(folder)
    home = root / "home"
    home.mkdir()
    worker = root / "worker"
    worker.write_text(fixture)
    worker.chmod(0o700)
    (home / "providers.json").write_text(json.dumps(dict(local=dict(
        command=[str(worker)], label="Local", provider="custom"))))
    env = dict(os.environ, HOME=folder, ACE_HOME=str(home), ACE_AGENT_MEMORY_MAX_MIB="64",
               ACE_NO_DESKTOP_NOTIFY="1", ACE_NO_VOICE_DISCOVERY="1")
    env.pop("GRADLE_OPTS", None)
    host = subprocess.Popen([binary, "daemon", "--host", "127.0.0.1", "--port", port,
                             "--workspace", folder, "--no-qr"], env=env, stdout=subprocess.DEVNULL)
    try:
        for _ in range(100):
            assert host.poll() is None
            try:
                assert any(w["path"] == folder for w in api("workspaces")["items"])
                break
            except OSError:
                time.sleep(.05)
        else:
            raise TimeoutError("Host startup")
        chat = "chats/" + api("chats", dict(target, completion_check=False))["id"]
        if "--pressure" in sys.argv:
            # Confine synthetic pressure to this disposable 256 MiB scope.
            origin = Path("/proc/self/cgroup").read_text()
            group = Path("/sys/fs/cgroup" + origin.strip().split("::")[1])
            assert (group / "memory.max").read_text().strip() == str(256*1024*1024)
            used = int((group / "memory.current").read_text())
            assert 0 < used < 196*1024*1024
            pressure = bytearray(216*1024*1024 - used)
            first = send("pressure probe 1")
            second = send("pressure probe 2")
            wait(lambda: sum(s["waiting"] for s in api("metrics").get("workloads", [])) == 2)
            api(chat + "/stop", dict(message_id=first["message_id"], active_only=True))
            assert reply(first)["status"] == "stopped"
            time.sleep(1.2)
            assert not (root / "launched").exists()
            del pressure
            assert reply(second)["status"] == "completed"
            assert (root / "launched").read_text() == origin
            assert not api("metrics").get("workloads")
            print("PASS low-memory queue, Stop, recovery and existing service limit preserved")
            sys.exit()
        held = send("hold sibling")
        wait((root / "sibling").exists)
        group = Path((root / "sibling").read_text())
        sample = wait(lambda: next((s for s in api("metrics").get("workloads", []) if
                                   s["task_id"] == held["task_id"] and (s["current_bytes"] or 0) > 16*1024*1024), None))
        assert sample["limit_bytes"] == 64*1024*1024 and sample["kind"] == "chat"
        assert api("activity")[0]["memory"][0]["task_id"] == held["task_id"]
        status = subprocess.check_output([binary, "--url", url, "status"], text=True)
        assert held["task_id"] in status and "/ 64 MiB RAM" in status, status
        failed = reply(send("exhaust fixture"))
        assert failed["status"] == "failed" and "64 MiB" in failed["error"], failed
        assert len(api("activity")) == 1 and group.exists()
        assert not any(m["role"] == "check" for m in api(chat + "/messages"))
        assert (root / "attempts").read_text().splitlines() == ["attempt"]
        assert reply(send("health probe"))["status"] == "completed"
        api(chat + "/stop", dict(message_id=held["message_id"], active_only=True))
        assert reply(held)["status"] == "stopped"
        wait(lambda: not group.exists())
        assert not api("metrics").get("workloads")
        print("PASS sibling survived, child memory counted, OOM not retried, detached child reaped on Stop")
        loop = api(chat + "/loop/start", dict(goal="exhaust fixture"))["loop"]
        paused = wait(lambda: next((item for item in api("loops") if item["id"] == loop["id"]
                                   and item["status"] != "running"), None))
        assert paused["status"] == "paused" and paused["iteration"] == 1, paused
        assert "64 MiB" in paused["last_summary"], paused
        print("PASS loop paused on first memory failure")
        verify = api("loops", dict(name="Verification", provider="conductor", goal="Verify",
                     workspace_path=folder, methodology="ralph_perpetual", infinite=True,
                     verify_command="python3 -c 'x=bytearray(96*1024*1024)'",
                     breaker_threshold=3, context_hygiene_pct=80, adversarial_review=False,
                     cooldown_secs=10, isolate_worktree=False))
        paused = wait(lambda: next((item for item in api("loops") if item["id"] == verify["id"]
                                   and item["status"] != "running"), None))
        assert paused["status"] == "paused" and "64 MiB" in paused["last_summary"], paused
        print("PASS verification command has a separate limit and pauses its loop")
        agent = api("agents", dict(provider="shell", workspace_path=folder,
                    prompt="python3 -c 'import time; time.sleep(.6); x=bytearray(96*1024*1024)'",
                    isolate_worktree=False))
        wait(lambda: any(s.get("agent_id") == agent["id"] and s["limit_bytes"] == 64*1024*1024
                         for s in api("metrics").get("workloads", [])))
        wait(lambda: any(a["id"] == agent["id"] and a["status"] == "failed" for a in api("agents")))
        assert host.poll() is None
        print("PASS standalone agent has its own memory limit")
        (root / "sibling").unlink()
        send("hold sibling")
        wait((root / "sibling").exists)
        group = Path((root / "sibling").read_text())
        assert group.exists()
        host.kill()
        host.wait(timeout=5)
        for _ in range(100):
            if not group.exists():
                break
            time.sleep(.05)
        assert not group.exists()
        print("PASS daemon crash cleans up the active worker subtree")
    finally:
        host.terminate()
        host.wait(timeout=5)

subprocess.run(["systemd-run", "--user", "--scope", "--quiet", "--collect",
                "--property=MemoryMax=256M", "--property=MemorySwapMax=0",
                "--", sys.executable, __file__, "--pressure"], check=True)
