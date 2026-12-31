"""Pipe the release bootstrap into Bash without contacting GitHub or a live host."""
import hashlib
import os
from pathlib import Path
from speech_fixture import speech_fixture
import shutil
import subprocess
import tarfile
import tempfile


def executable(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/bin/bash\nset -eu\n" + body + "\n")
    path.chmod(0o755)


def bundle(platform):
    root = base / f"ace-controller-{platform}"
    if platform.startswith("linux"):
        speech_fixture(root)
        executable(root / "ace", 'echo "$*" >> "$HOME/probes"')
        for item in ("install.sh", "ace-controller.service"):
            shutil.copy(Path("deploy") / item, root)
    else:
        contents = root / "ACE.app/Contents"
        executable(contents / "MacOS/AceLauncher", "exit 0")
        executable(contents / "MacOS/ace", "exit 0")
        shutil.copy("deploy/macos/Info.plist", contents)
    archive = dist / f"{root.name}.tar.gz"
    with tarfile.open(archive, "w:gz") as out:
        out.add(root, arcname=root.name)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    Path(f"{archive}.sha256").write_text(f"{digest}  {archive.name}\n")
    return archive


def run(os_name, arch, *args, reject=False, pinned=False, **extra):
    script = Path("install.sh").read_text()
    if pinned:
        script = script.replace(" tag=latest ", " tag=v0.4.4 ")
    env = dict(HOME=str(home), TMPDIR=str(tmp), PATH=f"{tools}:/usr/bin:/bin",
               OS_NAME=os_name, ARCH=arch, ASSETS=str(dist), **extra)
    result = subprocess.run(["bash", "-s", "--", *args], input=script, cwd=project,
                            env=env, text=True, capture_output=True, timeout=10)
    assert bool(result.returncode) == reject, (result.stdout, result.stderr)
    assert not list(tmp.iterdir()), "leftover download"
    assert not list((home / "Applications").glob(".ace-install.*")), "leftover staging"
    return result.stderr


with tempfile.TemporaryDirectory() as directory:
    base = Path(directory).resolve()
    home, project, dist, tmp, tools = [base / name for name in
                                      ("home", "My project", "dist", "tmp", "tools")]
    for folder in (home, project, dist, tmp, tools):
        folder.mkdir()
    executable(tools / "uname", 'if [[ $1 = -s ]]; then echo "$OS_NAME"; else echo "$ARCH"; fi')
    executable(tools / "systemd-run", 'while (( $# > 4 )); do shift; done; exec "$@"')
    executable(tools / "systemctl", """
test "$1" = --user
if [[ $2 == show ]]; then
    if [[ $3 == --property=MainPID ]]; then
        echo 123
    elif [[ -f $HOME/.config/systemd/user/ace-controller.service ]]; then
        echo LoadState=loaded
        echo MainPID=123
        echo ActiveState=active
        echo UnitFileState=enabled
    else
        echo LoadState=not-found
        echo ActiveState=inactive
        echo UnitFileState=
    fi
fi
""")
    executable(tools / "ss", 'echo "LISTEN 0 128 ${4#src } 0.0.0.0:* users:((ace,pid=123,fd=3))"')
    executable(tools / "gh", """
if [[ $1 = auth ]]; then test "${PRIVATE:-}" = yes; exit; fi
[[ "$*" = "release download -R github.com/zweck/ace-controller "* ]]
echo "$*" >> "$HOME/gh"
while (($#)); do
  case $1 in
    -D) dest=$2; shift 2 ;;
    -p) cp "$ASSETS/$2" "$dest/"; shift 2 ;;
    *) shift ;;
  esac
done
""")
    executable(tools / "curl", """
if [[ $* = *api/voice/config* ]]; then exit; fi
[[ $* = *"https://github.com/zweck/ace-controller/releases/"* ]]
echo "$*" >> "$HOME/curl"
while [[ $1 != https:* ]]; do shift; done
[[ $2 == -o ]]
cp "$ASSETS/${1##*/}" "$3"
""")
    executable(tools / "codesign", '[[ -z ${BAD_SIGNATURE:-} ]]')
    executable(tools / "ditto", 'cp -R "$1" "$2"')
    executable(tools / "plutil", 'grep -o "sh.ace.controller.macos" "$6"')
    executable(tools / "pgrep", 'test "${RUNNING:-}" = yes')
    executable(tools / "mv", """
if [[ $1 == */.ace-install.*/ACE.app && -n ${FAIL_SWAP:-} ]]; then exit 1; fi
exec /bin/mv "$@"
""")
    x86 = bundle("linux-x86_64")
    arm = bundle("linux-aarch64")
    bundle("macos-arm64")
    bundle("macos-x86_64")

    run("FreeBSD", "amd64", reject=True)
    run("Linux", "x86_64", "--port", "17171")
    assert f"latest/download/{x86.name}" in (home / "curl").read_text()
    config = home / ".config/ace-controller/config.env"
    original = config.read_text()
    assert f'ACE_WORKSPACE="{project}"' in original and 'ACE_PORT="17171"' in original
    run("Linux", "aarch64", PRIVATE="yes", pinned=True)
    private = (home / "gh").read_text()
    assert f"-p {arm.name} -p {arm.name}.sha256 v0.4.4" in private
    assert config.read_text() == original
    probes = (home / "probes").read_text().splitlines()
    assert "check-storage --service-pid 0" in probes
    assert "check-storage --service-pid 123" in probes
    assert "--url http://127.0.0.1:17171 status" in probes
    print("PASS public and private downloads, tag pinning and Linux settings")

    probes = (home / "probes").read_bytes()
    x86.write_bytes(x86.read_bytes() + b"corrupt")
    assert "SHA-256 mismatch" in run("Linux", "x86_64", reject=True, ACE_DIST_DIR=str(dist))
    Path(f"{arm}.sha256").unlink()
    run("Linux", "aarch64", reject=True)
    assert (home / "probes").read_bytes() == probes
    print("PASS corrupt and missing downloads stop before install")

    app = home / "Applications/ACE.app"
    run("Darwin", "arm64", "--port", "9090", reject=True)
    run("Darwin", "arm64", BAD_SIGNATURE="1", reject=True)
    assert not app.exists()
    run("Darwin", "arm64", pinned=True)
    assert "download/v0.4.4/ace-controller-macos-arm64" in (home / "curl").read_text()
    assert os.access(app / "Contents/MacOS/AceLauncher", os.X_OK)
    marker = app / "old"
    marker.touch()
    run("Darwin", "x86_64", RUNNING="yes", reject=True)
    run("Darwin", "x86_64", FAIL_SWAP="1", reject=True)
    assert marker.exists()
    run("Darwin", "x86_64", ACE_DIST_DIR=str(dist))
    assert not marker.exists()
    (app / "Contents/Info.plist").write_text("unrelated")
    run("Darwin", "x86_64", reject=True)
    assert (app / "Contents/Info.plist").read_text() == "unrelated"
    print("PASS simulated Mac install, signature failure, running app, rollback and unrelated app")

    # Execute exactly what users copy into a plain shell, without relying on
    # pipefail in their profile. A failing download may have produced bytes.
    def commands(path):
        return [line for line in Path(path).read_text().splitlines() if "| bash" in line]

    examples = commands("README.md")
    assert len(examples) == 2 and examples == commands("docs/releases.md")
    for name, command in zip(("curl", "gh"), examples):
        assert name + " " in command
        executable(tools / name, """
if [[ $DOWNLOAD == empty ]]; then exit 0; fi
if [[ $DOWNLOAD == missing ]]; then exit 22; fi
echo 'touch "$HOME/ran"'
if [[ $DOWNLOAD == partial ]]; then exit 18; fi
if [[ $DOWNLOAD == broken ]]; then echo 'exit 7'; fi
""")
        for outcome in ("missing", "empty", "partial", "broken", "ok"):
            ran = home / "ran"
            ran.unlink(missing_ok=True)
            result = subprocess.run(["bash", "-c", command], cwd=project, timeout=5,
                                    env=dict(HOME=str(home), PATH=f"{tools}:/usr/bin:/bin",
                                             DOWNLOAD=outcome))
            assert (result.returncode == 0) == (outcome == "ok"), (name, outcome)
            assert ran.exists() == (outcome in ("broken", "ok")), (name, outcome)
    print("PASS both documented commands reject failed, empty and partial downloads and propagate installer failure")
