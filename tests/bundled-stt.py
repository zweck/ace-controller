"""Test the actual host bundle with no user files, Node on PATH or speech settings."""
from base64 import b64encode
import json
from pathlib import Path
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from urllib.error import URLError
from urllib.request import ProxyHandler, Request, build_opener
import wave

binary = Path(sys.argv[1]).resolve()
with wave.open(sys.argv[2]) as wav:
    assert (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) == (16000, 1, 2)
    audio = b64encode(wav.readframes(wav.getnframes())).decode()
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    port = str(sock.getsockname()[1])
http = build_opener(ProxyHandler({}))


def api(path, body=None):
    req = Request(f"http://127.0.0.1:{port}/api/{path}",
                  json.dumps(body).encode() if body else None, {"Content-Type": "application/json"})
    with http.open(req, timeout=20 if body else 10) as response:
        return json.load(response)


with TemporaryDirectory() as home:
    with subprocess.Popen([binary, "daemon", "--host", "127.0.0.1", "--port", port,
                           "--workspace", home, "--no-qr"], cwd=home, stdout=subprocess.DEVNULL,
                          env=dict(HOME=home, PATH=home, ACE_NO_DESKTOP_NOTIFY="1")) as daemon:
        try:
            for _ in range(100):
                assert daemon.poll() is None, "Host exited before startup"
                try:
                    api("health")
                    break
                except URLError:
                    time.sleep(.05)
            info = api("voice/transcribe")
            assert info["available"] is True and info["cold_start"] is True
            assert api("metrics")["voice_models_loaded"] is False
            start = time.monotonic()
            text = api("voice/transcribe", {"pcm16": audio})["text"]
            assert "old portrait" in text.lower(), text
            print(f"Cold transcription took {time.monotonic() - start:.2f} s")
            assert api("voice/transcribe")["cold_start"] is False
            assert api("metrics")["voice_models_loaded"] is True
            print("PASS bundled Parakeet on a clean host", text)
        finally:
            daemon.terminate()
