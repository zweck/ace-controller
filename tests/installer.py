"""Exercise Linux service upgrades without systemd, network access or a real install."""
from pathlib import Path
import shutil
import stat
import subprocess
from tempfile import TemporaryDirectory


def stub(name, script):
    path = tools / name
    path.write_text("#!/bin/sh\nset -eu\n" + script + "\n")
    path.chmod(0o700)


def install(*options, port=7070, reject=False):
    old = config.read_bytes() if config.exists() else None
    result = subprocess.run([tools / "install.sh", "--no-tts-prompt", *options],
                            cwd=home, env=dict(HOME=str(home), PATH=search),
                            capture_output=True, text=True, timeout=10)
    if reject:
        assert result.returncode != 0
        assert (config.read_bytes() if config.exists() else None) == old
        return
    assert result.returncode == 0, result.stderr
    assert (home / "probe").read_text().strip() == f"--url http://127.0.0.1:{port} status"
    (home / "probe").unlink()
    assert stat.S_IMODE(config.stat().st_mode) == 0o600
    if old and options:
        assert backup.read_bytes() == old and stat.S_IMODE(backup.stat().st_mode) == 0o600
    assert not (home / "executed").exists()
    return config.read_text()


with TemporaryDirectory() as folder:
    home = Path(folder).resolve()
    tools = home / "test bundle"
    tools.mkdir()
    for name in ("install.sh", "ace-controller.service"):
        shutil.copy(Path("deploy") / name, tools)
    stub("systemctl", 'test "$1" = --user')
    stub("curl", "exit 0")
    stub("ip", 'echo "1: test inet 192.0.2.10/24"')
    stub("ace", 'if [ "$1" = --url ]; then echo "$*" > "$HOME/probe"; fi')
    config = home / ".config/ace-controller/config.env"
    backup = config.with_suffix(".env.previous")
    search = f"{tools}:/usr/bin:/bin"
    install("--port", "65536", reject=True)
    install("--workspace", home / "missing", reject=True)
    install("--address", "127.0.0.1", reject=True)
    assert install() == f'ACE_WORKSPACE="{home}"\nACE_PORT="7070"\nPATH="{search}"\n'
    assert not backup.exists()
    print("PASS first install and invalid options")

    # A later installer runs from a different directory with a different PATH.
    search += ":/new"
    project = home / 'My "project"'
    project.mkdir()
    custom = r'''# Preserve all of these literally
PATH="/custom/bin:/usr/bin"
ACE_TTS_VOICE="Test"
EXTRA="$(touch executed)"
'''
    workspace = f'ACE_WORKSPACE="{project}"\n'.replace('"project"', r'\"project\"')
    address = 'ACE_MESH_IP="192.0.2.1"\n'
    saved = workspace + "ACE_PORT=17070\n" + address + custom
    config.write_text(saved)
    assert install(port=17070) == saved and not backup.exists()
    assert install("--port", "17071", port=17071) == workspace + address + custom + 'ACE_PORT="17071"\n'
    print("PASS plain and port-only upgrade, custom settings, literal values and private backup")

    keep = custom + 'ACE_PORT="17071"\n'
    assert install("--workspace", home, port=17071) == address + keep + f'ACE_WORKSPACE="{home}"\n'
    config.write_text(config.read_text() + " ACE_MESH_IP=192.0.2.9\n")
    keep += f'ACE_WORKSPACE="{home}"\n'
    assert install("--local", port=17071) == keep
    assert install("--address", "192.0.2.10", port=17071) == keep + 'ACE_MESH_IP="192.0.2.10"\n'
    assert install("--local", "--workspace", project, port=17071) == custom + 'ACE_PORT="17071"\n' + workspace
    install("--port", "0", reject=True)
    install("--address", "192.0.2.3", reject=True)
    print("PASS workspace, duplicate address, --local, --address and combined overrides")

    for continued in ('"first\nACE_PORT=1\nlast"', "'first\nACE_PORT=1\nlast'", "first\\\nACE_PORT=1"):
        config.write_text(saved + "MORE=" + continued + "\n")
        install("--port", "17071", reject=True)
    config.write_text(saved.replace("17070", "invalid"))
    install("--local", reject=True)
    config.write_text(saved.replace("17070", "'17070'"))
    install("--workspace", home, port=17070)
    print("PASS quoted port and safe failure on malformed ports or multiline assignments")
