"""Unix storage regression checks with a disposable home, daemon and provider."""
from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import socket
import sqlite3
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener
from uuid import uuid4

binary = Path(os.environ.get("ACE_TEST_BIN", "target/release-min/ace")).resolve()
before = Path(os.environ.get("ACE_TEST_BEFORE_BIN", binary)).resolve()
http = build_opener(ProxyHandler({}))


def mode(path):
    return stat.S_IMODE(path.stat().st_mode)


def database_files(folder):
    return [folder / ("ace.db" + suffix) for suffix in ("", "-wal", "-shm")]


def preflight(directory=None, *, reject=False, service_pid=None):
    env = dict(HOME=str(home), PATH=str(home))
    if directory is not None:
        env["ACE_HOME"] = str(directory)
    command = [binary, "check-storage"]
    if service_pid is not None:
        command.extend(["--service-pid", str(service_pid)])
    result = subprocess.run(command, env=env, capture_output=True, timeout=10)
    if service_pid is not None and reject:
        assert b"already using" in result.stderr, result.stderr
    assert bool(result.returncode) == reject, result.stderr


@contextmanager
def daemon(executable, directory=None, *, port=None, reject=None):
    env = dict(HOME=str(home), PATH=str(home), ACE_NO_VOICE_DISCOVERY="1",
               ACE_NO_DESKTOP_NOTIFY="1")
    if directory is not None:
        env["ACE_HOME"] = str(directory)
    if port is None:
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
                error = proc.stderr.read()
                assert reject in error, error
                yield
                return
            # The daemon binds before it initializes storage. A connection
            # can succeed before the first health response is available.
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                assert proc.poll() is None, proc.stderr.read()
                try:
                    api("health")
                    break
                except (URLError, TimeoutError):
                    time.sleep(.05)
            else:
                raise TimeoutError("ACE did not start")
            api.port = port
            api.pid = proc.pid
            yield api
        finally:
            # Force recovery of the real WAL and SHM on the next launch.
            proc.kill()


with TemporaryDirectory() as folder:
    home = Path(folder)
    data = home / ".ace"
    preflight()
    assert not data.exists()
    agent = home / "codex"
    agent.write_text("""#!/bin/sh
if [ -f "$HOME/links" ]; then
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"[DB](live/ace.db) [SHM](live/ace.db-shm)"}}'
    exit 0
fi
i=0
while [ "$i" -lt 150 ]; do
    i=$((i + 1))
    [ -f "$HOME/hold" ] || [ -f "$HOME/hold-$ACE_TASK_ID" ] || break
    /bin/sleep 0.1
done
echo '{"type":"item.completed","item":{"type":"agent_message","text":"Fixture reply"}}'
""")
    agent.chmod(0o700)
    with daemon(binary, home / "new" / "data"):
        fresh = home / "new" / "data"
        assert mode(fresh) == mode(fresh.parent) == 0o700
        assert all(mode(path) == 0o600 for path in database_files(fresh))
    print("PASS new private data under umask 000")

    # Reject the attention write after the status update, rolling back the
    # whole finish transaction. Keep a second worker alive through recovery.
    recovery = home / "finish-retry"
    with daemon(binary, recovery) as api, closing(sqlite3.connect(recovery / "ace.db")) as db:
        target = dict(provider="codex", mode="read-only")
        cid = api("chats", dict(**target, completion_check=False))["id"]
        chat = "chats/" + cid
        hold = home / "hold"
        hold.touch()
        first, peer = [
            api(chat + "/messages", dict(**target, text=text, new_task=True, request_id=str(uuid4())))
            for text in ("First worker", "Other worker")
        ]
        mid = first["message_id"]
        peer_hold = home / ("hold-" + peer["task_id"])
        peer_hold.touch()
        db.execute(f"""CREATE TRIGGER fail_finish BEFORE INSERT ON chat_attention
                       WHEN NEW.message_id = {mid}
                       BEGIN SELECT RAISE(ABORT, 'simulated storage failure'); END""")
        hold.unlink()
        for _ in range(100):
            if [run["message_id"] for run in api("activity")] == [peer["message_id"]]:
                break
            time.sleep(.05)
        else:
            raise AssertionError(api("activity"))
        assert db.execute("SELECT status FROM messages WHERE id=?", (mid,)).fetchone() == ("running",)
        for detail in (api(chat), next(c for c in api("chats") if c["id"] == cid)):
            assert detail["active_messages"] == [peer["message_id"]], detail
            assert detail["active_message"] == peer["message_id"] and detail["active_subagents"] == 1
            assert detail["active_from"] == peer["message_id"] - 1
        tasks = {task["id"]: task["status"] for task in api(chat + "/tasks")["items"]}
        assert tasks == {mid: "completed", peer["message_id"]: "running"}, tasks
        reply = api(chat + "/messages?task_id=" + first["task_id"])[-1]
        assert reply["status"] == "completed" and reply["text"] == "Fixture reply", reply

        db.execute("DROP TRIGGER fail_finish")
        for _ in range(120):
            saved = db.execute("""SELECT status,kind FROM messages m JOIN chat_attention a
                                  ON a.message_id=m.id WHERE m.id=?""", (mid,)).fetchone()
            if saved == ("completed", "unread"):
                break
            time.sleep(.05)
        else:
            raise AssertionError(saved)
        assert api(chat)["active_messages"] == [peer["message_id"]]
        peer_hold.unlink()
        for _ in range(100):
            if not api("activity"):
                break
            time.sleep(.05)
        assert not api(chat)["active_messages"]
        assert api(chat)["active_subagents"] == 0
    with daemon(binary, recovery) as api:
        assert [t["status"] for t in api(chat + "/tasks")["items"]] == ["completed", "completed"]
    print("PASS failed final write clears only the finished worker and retries without a restart")

    # Hold an actual reply across duplicate launch attempts. Even the
    # first launch after upgrading an older host must check the port first.
    live = home / "live"
    hold = home / "hold"
    with daemon(before, live) as api:
        chat = "chats/" + api("chats", dict(provider="codex", mode="read-only",
                                             completion_check=False))["id"]
        links = home / "links"
        links.touch()
        api(chat + "/messages", dict(provider="codex", mode="read-only", text="Links",
                                    request_id=str(uuid4())))
        for _ in range(100):
            messages = api(chat + "/messages")
            if messages and messages[-1]["status"] == "completed" and "[DB]" in messages[-1]["text"]:
                link = messages[-1]
                break
            time.sleep(.05)
        else:
            raise AssertionError(messages)
        links.unlink()
        hold.touch()
        api(chat + "/messages", dict(provider="codex", mode="read-only", text="Hold",
                                    request_id=str(uuid4())))
        for _ in range(100):
            messages = api(chat + "/messages")
            if messages and messages[-1]["status"] == "running":
                break
            time.sleep(.05)
        assert messages[-1]["status"] == "running", messages
        preflight(live)
        if sys.platform == "linux":
            # Only the process systemd is about to replace may hold the DB.
            preflight(live, service_pid=0, reject=True)
            preflight(live, service_pid=api.pid)
            uri = (live / "ace.db").as_uri() + "?mode=ro"
            with closing(sqlite3.connect(uri, uri=True)) as viewer:
                assert viewer.execute("SELECT count(*) FROM chats").fetchone()[0] > 0
                preflight(live, service_pid=api.pid, reject=True)
                assert api(chat + "/messages")[-1]["status"] == "running"
            preflight(live, service_pid=api.pid)
            print("PASS upgrade preflight exempts only the service and detects an idle read-only viewer")
        with daemon(binary, live, port=api.port, reject=b"Could not bind ACE"):
            assert api(chat + "/messages")[-1]["status"] == "running"
        with daemon(binary, live, reject=b"already using"):
            assert api(chat + "/messages")[-1]["status"] == "running"
        # On native CI the previous binary defaults to this build. Simulate
        # a pre-daemon.lock host by moving only its lock out of the way in
        # this disposable directory. SQLite and the running turn stay live.
        lock = live / "daemon.lock"
        if lock.exists():
            lock.rename(live / "held.lock")
        with daemon(binary, live, reject=b"already using"):
            assert api(chat + "/messages")[-1]["status"] == "running"
        # A failed preview can still open and close the database in the
        # running process. POSIX then drops that process's locks on the file.
        for name in ("ace.db", "ace.db-shm"):
            try:
                api(chat + "/linked-file", dict(message_id=link["id"], href="live/" + name,
                                                inspect=True))
            except HTTPError as exc:
                assert exc.code == 415, exc
            else:
                raise AssertionError("unexpected database preview")
            with daemon(binary, live, reject=b"already using"):
                assert api(chat + "/messages")[-1]["status"] == "running"
        print("PASS failed database and shared-memory previews preserve duplicate protection")
        unrelated = home / "unrelated-home"
        with daemon(binary, unrelated, port=api.port, reject=b"Could not bind ACE"):
            assert not unrelated.exists()
        with daemon(binary, unrelated):
            assert api(chat + "/messages")[-1]["status"] == "running"
        hold.unlink()
        for _ in range(100):
            reply = api(chat + "/messages")[-1]
            if reply["status"] == "completed":
                break
            time.sleep(.05)
        assert reply["status"] == "completed" and reply["text"] == "Fixture reply", reply
    with daemon(binary, live) as api:
        assert api(chat + "/messages")[-1] == reply
    print("PASS duplicate launches with and without the old host lock preserve live replies, separate homes and restart work")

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
    preflight()
    assert mode(data) == 0o755
    assert all(mode(path) == 0o644 for path in database_files(data) + [journal])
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
    for permissions in (0o500, 0o777):
        custom.chmod(permissions)
        preflight(custom, reject=True)
        assert mode(custom) == permissions
    with daemon(binary, custom, reject=b"cannot secure ACE data directory"):
        assert mode(custom) == 0o777
    print("PASS custom directory unchanged, shared writable directory rejected")

    other = home / "other"
    other.mkdir()
    link = home / "link"
    link.symlink_to(other)
    preflight(str(link) + "/", reject=True)
    with daemon(binary, str(link) + "/", reject=b"cannot secure ACE data directory"):
        assert not list(other.iterdir())

    target = home / "unrelated"
    target.write_text("unchanged")
    target.chmod(0o644)
    unsafe = home / "unsafe"
    unsafe.mkdir(mode=0o700)
    for path in database_files(unsafe) + [unsafe / "ace.db-journal", unsafe / "daemon.lock"]:
        for link in (os.symlink, os.link):
            path.unlink(missing_ok=True)
            link(target, path)
            preflight(unsafe, reject=True)
            error = b"daemon.lock" if path.name == "daemon.lock" else b"failed to open sqlite db"
            with daemon(binary, unsafe, reject=error):
                assert mode(target) == 0o644 and target.read_text() == "unchanged"
            path.unlink()
    print("PASS preflight and startup refuse linked databases, sidecars and locks without touching targets")
