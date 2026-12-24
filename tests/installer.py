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
        return result.stderr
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
    stub("systemctl", """
test "$1" = --user
echo "$2" >> "$HOME/events"
if [ -e "$HOME/fail-$2" ]; then
    rm "$HOME/fail-$2"
    exit 1
fi
case "$2" in
    is-active) test -f "$HOME/active" ;;
    is-enabled) test -f "$HOME/enabled" ;;
    restart) touch "$HOME/active" ;;
    enable) touch "$HOME/enabled" ;;
    stop) rm -f "$HOME/active" ;;
    disable) rm -f "$HOME/enabled" ;;
    show-environment|daemon-reload) ;;
    *) exit 2 ;;
esac
""")
    stub("systemd-run", """
test "$1" = --user
while [ "$#" -gt 2 ]; do
    case "$1" in
        --property=EnvironmentFile=*) file=${1#--property=EnvironmentFile=} ;;
        --working-directory=*) cd "${1#*=}" ;;
    esac
    shift
done
test "$PWD" = "$HOME" && test -s "$file" && test "$2" = check-storage || exit 2
cp "$file" "$HOME/checked"
exec "$@"
""")
    stub("sleep", "exit 0")
    stub("mv", """
if [ -e "$HOME/fail-swap" ] && [ "$3" = "$HOME/.config/systemd/user/ace-controller.service" ]; then
    rm "$HOME/fail-swap"
    exit 1
fi
exec /bin/mv "$@"
""")
    stub("curl", "exit 0")
    stub("ip", 'echo "1: test inet 192.0.2.10/24"')
    stub("ace", 'if [ "$1" = --url ]; then echo "$*" > "$HOME/probe"; fi')
    config = home / ".config/ace-controller/config.env"
    backup = config.with_suffix(".env.previous")
    search = f"{tools}:/usr/bin:/bin"
    app = home / ".local/bin/ace"
    unit = home / ".config/systemd/user/ace-controller.service"
    active, enabled = home / "active", home / "enabled"
    for failure in ("enable", "restart"):
        (home / ("fail-" + failure)).touch()
        install(reject=True)
        assert not any(p.exists() for p in (app, unit, config, backup, active, enabled))
    print("PASS failed first install leaves no service, executable or settings")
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

    # The replacement must be distinguishable from the existing installation.
    unit.write_text("# prior unit\n" + unit.read_text())
    app.write_text(app.read_text() + "\n# prior binary\n")
    original = {p: (p.read_bytes(), p.stat().st_mode) for p in (config, backup, unit, app)}
    stub("ace", """
case "$1" in
    check-storage) test ! -L "$HOME/.ace" ;;
    --url) test ! -f "$HOME/fail-health" ;;
esac
""")
    events = home / "events"
    events.write_text("")
    storage = home / ".ace"
    storage.symlink_to(project)
    inode = app.stat().st_ino
    install("--port", "9999", reject=True)
    assert 'ACE_PORT="9999"' in (home / "checked").read_text()
    assert events.read_text().splitlines() == ["show-environment"]
    assert app.stat().st_ino == inode
    storage.unlink()
    print("PASS storage preflight uses proposed settings before touching the installation")

    for failure in ("swap", "daemon-reload", "restart", "health"):
        marker = home / ("fail-" + failure)
        marker.touch()
        events.write_text("")
        error = install("--port", "9999", reject=True)
        marker.unlink(missing_ok=True)
        assert "Previous installation restored" in error, error
        assert active.exists() and enabled.exists()
        if failure in ("restart", "health"):
            assert events.read_text().splitlines().count("restart") == 2
            assert (home / "probe").read_text().strip() == "--url http://127.0.0.1:17070 status"
            (home / "probe").unlink()
        else:
            assert "restart" not in events.read_text()
        for p, old in original.items():
            assert (p.read_bytes(), p.stat().st_mode) == old, p
    print("PASS failed swap, reload, restart and health restore files and the active service")

    active.unlink()
    enabled.unlink()
    (home / "fail-health").touch()
    events.write_text("")
    error = install(reject=True)
    assert "Previous installation restored" in error, error
    assert not active.exists() and not enabled.exists()
    assert events.read_text().splitlines().count("restart") == 1
    for p, old in original.items():
        assert (p.read_bytes(), p.stat().st_mode) == old, p
    assert not list(home.rglob(".ace-install.*"))
    assert set(config.parent.iterdir()) == {config, backup}
    print("PASS rollback leaves an inactive, disabled service inactive and disabled")
