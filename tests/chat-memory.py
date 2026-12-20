"""Run a reproducible chat workload against a release daemon and a fixture CLI."""
import json
import os
import pathlib
import subprocess
import tempfile
import time
import urllib.request
import uuid

base = "http://127.0.0.1:17855/api/"


def request(route, body=None):
    payload = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + route, payload, {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=5) as response:
        return json.load(response)


def exercise():
    for _ in range(100):
        try:
            before = request("metrics")["rss_mb"]
            break
        except OSError:
            time.sleep(0.1)
    else:
        raise RuntimeError("Startup timeout")
    chat = request("chats", {"provider": "codex"})
    route = "chats/" + chat["id"]
    samples = [before]
    for i in range(1280):
        message = {"request_id": str(uuid.uuid4()), "text": f"Round {i}", "provider": "codex"}
        request(route + "/messages", message)
        for _ in range(100):
            if not request(route)["active_message"]:
                break
            time.sleep(0.005)
        else:
            raise RuntimeError("Turn timeout")
        if i % 20 == 19:
            page = request(route + "/messages")
            assert len(page) == 30 and len(page[-1]["text"]) == 4096
            samples.append(request("metrics")["rss_mb"])
    assert request(route + "/messages?before=3")[1]["id"] == 2
    print(json.dumps({"turns": 1280, "samples_mb": samples, "peak_sample_mb": max(samples),
                      "final_mb": samples[-1]}))
    assert samples[-1] < 15, "Idle RSS above target"


with tempfile.TemporaryDirectory(prefix="ace-memory-") as work:
    cli = pathlib.Path(work) / "codex"
    event = {"type": "item.completed", "item": {"type": "agent_message", "text": "a" * 4096}}
    cli.write_text("#!/bin/sh\nprintf '%s\\n' '" + json.dumps(event) + "'\n")
    cli.chmod(0o700)
    env = dict(os.environ, PATH=work + ":" + os.environ["PATH"], ACE_HOME=work,
               TOKIO_WORKER_THREADS="2", MALLOC_ARENA_MAX="2")
    env.pop("ACE_MESH_IP", None)
    server = subprocess.Popen([env.get("ACE_TEST_BIN","target/release/ace"), "daemon", "--host", "127.0.0.1",
                               "--port", "17855", "--no-qr", "--workspace", work],
                              env=env, stdout=subprocess.DEVNULL)
    try:
        time.sleep(0.15)
        assert server.poll() is None
        exercise()
    finally:
        server.terminate()
        server.wait(timeout=5)
