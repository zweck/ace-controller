"""Unix storage regression checks with a disposable home, daemon and provider."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import socket
import stat
import subprocess
from tempfile import TemporaryDirectory
import time
from urllib.error import URLError
from urllib.request import ProxyHandler, Request, build_opener
from uuid import uuid4

binary = Path(os.environ.get("ACE_TEST_BIN", "target/release-min/ace")).resolve()
before = Path(os.environ.get("ACE_TEST_BEFORE_BIN", binary)).resolve()
http = build_opener(ProxyHandler({}))


def mode(path):
    return stat.S_IMODE(path.stat().st_mode)


def database_files(folder):
    return [folder / ("ace.db" + suffix) for suffix in ("", "-wal", "-shm")]


@contextmanager
def daemon(executable, directory=None, reject=False):
    env = dict(HOME=str(home), PATH=str(home), ACE_NO_VOICE_DISCOVERY="1",
               ACE_NO_DESKTOP_NOTIFY="1")
    if directory is not None:
        env["ACE_HOME"] = str(directory)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = str(sock.getsockname()[1])

    def api(path, data=None):
        request = Request("http://127.0.0.1:" + port + "/api/" + path,
                          json.dumps(data).encode() if data else None,
                          {"Content-Type": "application/json"})
        with http.open(request, timeout=2) as response:
            return json.load(response)

    with subprocess.Popen([executable, "daemon", "--host", "127.0.0.1", "--port", port,
                           "--workspace", home, "--no-qr"], env=env, umask=0,
                          stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as proc:
        try:
            if reject:
                assert proc.wait(timeout=4) != 0
                assert b"failed to open sqlite db" in proc.stderr.read()
                yield
                return
            for _ in range(100):
                assert proc.poll() is None, proc.stderr.read()
                try:
                    api("health")
                    break
                except URLError:
                    time.sleep(.05)
            else:
                raise TimeoutError("ACE did not start")
            yield api
        finally:
            # Force recovery of the real WAL and SHM on the next launch.
            proc.kill()


with TemporaryDirectory() as folder:
    home = Path(folder)
    data = home / ".ace"
    agent = home / "codex"
    agent.write_text("""#!/bin/sh
echo '{"type":"item.completed","item":{"type":"agent_message","text":"Fixture reply"}}'
""")
    agent.chmod(0o700)
    with daemon(binary, home / "new" / "data"):
        fresh = home / "new" / "data"
        assert mode(fresh) == mode(fresh.parent) == 0o700
        assert all(mode(path) == 0o600 for path in database_files(fresh))
    print("PASS new private data under umask 000")

    with daemon(before) as api:
        chat = "chats/" + api("chats", dict(provider="codex", mode="read-only",
                                             completion_check=False))["id"]
        api(chat + "/messages", dict(provider="codex", mode="read-only", text="Hello",
                                    request_id=str(uuid4())))
        for _ in range(100):
            saved = api(chat + "/messages")
            if saved and saved[-1]["status"] == "completed" and saved[-1]["text"] == "Fixture reply":
                break
            time.sleep(.05)
        assert saved[-1]["text"] == "Fixture reply", saved
    data.chmod(0o755)
    journal = data / "ace.db-journal"
    journal.touch()
    for path in database_files(data) + [journal]:
        path.chmod(0o644)
    with daemon(binary) as api:
        assert mode(data) == 0o700
        assert all(mode(path) == 0o600 for path in database_files(data))
        assert not journal.exists() or mode(journal) == 0o600
        assert api(chat)["mode"] == "read-only"
        assert api(chat + "/messages") == saved
    print("PASS restart preserved messages and mode, tightened existing directory and SQLite files")

    custom = home / "project"
    custom.mkdir()
    custom.chmod(0o755)
    with daemon(binary, custom):
        assert mode(custom) == 0o755
        assert all(mode(path) == 0o600 for path in database_files(custom))
    custom.chmod(0o777)
    with daemon(binary, custom, reject=True):
        assert mode(custom) == 0o777
    print("PASS custom directory unchanged, shared writable directory rejected")

    other = home / "other"
    other.mkdir()
    link = home / "link"
    link.symlink_to(other)
    with daemon(binary, str(link) + "/", reject=True):
        assert not list(other.iterdir())

    target = home / "unrelated"
    target.write_text("unchanged")
    target.chmod(0o644)
    unsafe = home / "unsafe"
    unsafe.mkdir(mode=0o700)
    for path in database_files(unsafe) + [unsafe / "ace.db-journal"]:
        for link in (path.symlink_to, path.hardlink_to):
            path.unlink(missing_ok=True)
            link(target)
            with daemon(binary, unsafe, reject=True):
                assert mode(target) == 0o644 and target.read_text() == "unchanged"
            path.unlink()
    print("PASS linked databases and sidecars refused without touching their targets")
