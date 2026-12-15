"""Emit the Go runtime and linked module license texts for the standalone helper."""
from pathlib import Path
from subprocess import check_output


def go(*args):
    return check_output(["go", *args], text=True).strip()


def notice(name, folder):
    files = [p for p in folder.iterdir() if p.name.lower() in
             {"license", "license.txt", "license.md", "copying", "notice", "notice.txt"} and p.is_file()]
    if not files:
        raise RuntimeError(f"No license file found for {name}")
    print(name, "\n" + "=" * 60)
    for path in sorted(files):
        print(path.read_text(), "\n")


notice(go("env", "GOVERSION"), Path(go("env", "GOROOT")))
modules = go("list", "-mod=readonly", "-tags=ts_omit_logtail", "-deps", "-f",
             "{{if .Module}}{{if not .Module.Main}}{{.Module.Path}} {{.Module.Version}} {{.Module.Dir}}{{end}}{{end}}",
             "./cmd/openuu-tailscale")
for line in sorted(set(modules.splitlines())):
    if line:
        module, version, directory = line.split(" ", 2)
        notice(f"{module} {version}", Path(directory))
