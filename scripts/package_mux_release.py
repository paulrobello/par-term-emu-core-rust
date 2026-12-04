#!/usr/bin/env python3
"""Package the standalone par-mux release binaries (deployment.yml build-mux-binaries).

Stages a built ``par-mux`` executable together with ``LICENSE`` and a generated
short install note, archives it as ``par-mux-v<version>-<target>.tar.gz`` (Unix
targets) or ``.zip`` (Windows targets), and writes a ``sha256sum -c``-compatible
per-target checksum file. The github-release job concatenates the per-target
checksum files into the release-level ``par-mux-v<version>-SHA256SUMS.txt``.

Pure python3 stdlib so it runs identically on every CI host. Tar members get
normalized mtimes/ownership for reproducible archives; the executable bit is
preserved (tar stores the on-disk mode; zip entries carry it in their external
attributes so Unix unzip tools restore it).

With ``--self-test`` it builds a fake binary in a temp tree and verifies
archive layout, exec-bit preservation, and checksum integrity — same shape as
the mux/FFI docs gates.
"""

from __future__ import annotations

import argparse
import hashlib
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path

BIN_NAME = "par-mux"
LICENSE_NAME = "LICENSE"
INSTALL_NOTE_NAME = "INSTALL.md"
COMPLETIONS_DIR_NAME = "completions"
APP_BUNDLE_NAME = "Par-mux.app"

WINDOWS_TARGET_SUFFIX = "-windows-msvc"


def normalize(info: tarfile.TarInfo) -> tarfile.TarInfo:
    info.mtime = info.uid = info.gid = 0
    info.uname = info.gname = ""
    return info


def archive_name(version: str, target: str) -> str:
    ext = "zip" if target.endswith(WINDOWS_TARGET_SUFFIX) else "tar.gz"
    return f"{BIN_NAME}-v{version}-{target}.{ext}"


def checksum_name(version: str, target: str) -> str:
    return f"{BIN_NAME}-v{version}-{target}.sha256"


def install_note(
    version: str, target: str, windows: bool, app_bundle: bool = False
) -> str:
    name = f"{BIN_NAME}.exe" if windows else BIN_NAME
    if windows:
        lines = [
            f"par-mux v{version} ({target}) — terminal multiplexer daemon and client.",
            "",
            "Install:",
            f"1. Extract the archive; it contains {name}, LICENSE, and this note.",
            "2. Create a directory for the executable, e.g. %LOCALAPPDATA%\\Programs\\par-mux,",
            f"   and copy {name} into it.",
            "3. Add that directory to your PATH (System Properties > Environment Variables),",
            "   then open a new terminal and run: par-mux --version",
            "",
            "Verify the download (in a terminal with the archive and checksum file):",
            "  certutil -hashfile <archive> SHA256",
        ]
    else:
        lines = [
            f"par-mux v{version} ({target}) — terminal multiplexer daemon and client.",
            "",
            "Install:",
            f"1. Extract the archive: tar -xzf {BIN_NAME}-v{version}-{target}.tar.gz",
            "2. Copy the executable onto your PATH:",
            f"   install -m 755 {BIN_NAME}-v{version}-{target}/{name} ~/.local/bin/{name}",
            "3. Ensure ~/.local/bin is on PATH, then run: par-mux --version",
            "",
            "Verify the download against the release checksum file:",
            f"  sha256sum -c par-mux-v{version}-SHA256SUMS.txt",
        ]
        if app_bundle:
            lines += [
                "",
                "macOS TCC shim (Par-mux.app in this archive):",
                "Optional but recommended on macOS: the app bundle is the only daemon-start",
                "shape whose panes inherit TCC grants (Screen Recording, Accessibility,",
                "Microphone, Local Network) from a stable, signed bundle identity. Install it",
                "after the par-mux binary is on PATH:",
                "",
                f"  cp -R {BIN_NAME}-v{version}-{target}/{APP_BUNDLE_NAME} /Applications/",
                "",
                "The launcher checks $PAR_MUX_BIN, ~/.cargo/bin, ~/.local/bin, then",
                "/usr/local/bin. If you have an older cargo install, set PAR_MUX_BIN",
                "to the new executable's absolute path. Do not modify or re-sign the app.",
            ]
    lines += [
        "",
        "Shell completions (also in the archive's completions/ directory, and printable",
        "any time with `par-mux completion <shell>`):",
        "  bash:       par-mux completion bash > ~/.local/share/bash-completion/completions/par-mux",
        "  zsh:        par-mux completion zsh > ~/.zfunc/_par-mux   (a directory on $fpath)",
        "  fish:       par-mux completion fish > ~/.config/fish/completions/par-mux.fish",
        "  powershell: see completions/_par-mux.ps1 in the archive",
        "",
        "The executable is standalone: no Python and no par-term installation required.",
        "It includes the `attach` client. Docs: https://github.com/paulrobello/par-term-emu-core-rust",
    ]
    return "\n".join(lines) + "\n"


def package(
    bin_path: Path,
    version: str,
    target: str,
    output_dir: Path,
    license_path: Path,
    completions_dir: Path | None = None,
    app_bundle_path: Path | None = None,
) -> list[Path]:
    """Stage and archive one binary. Returns the created archive + checksum paths."""
    if not bin_path.is_file():
        raise SystemExit(f"ERROR: binary not found: {bin_path}")
    if not license_path.is_file():
        raise SystemExit(f"ERROR: LICENSE not found: {license_path}")

    if app_bundle_path is not None:
        if not target.endswith("-apple-darwin"):
            raise SystemExit("ERROR: --app-bundle requires a macOS target")
        if not (app_bundle_path / "Contents/MacOS/Par-mux").is_file():
            raise SystemExit(f"ERROR: missing app launcher: {app_bundle_path}")

    windows = target.endswith(WINDOWS_TARGET_SUFFIX)
    top = f"{BIN_NAME}-v{version}-{target}"
    output_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="mux-pkg-") as tmp:
        stage = Path(tmp) / top
        stage.mkdir()
        staged_bin = stage / (f"{BIN_NAME}.exe" if windows else BIN_NAME)
        staged_bin.write_bytes(bin_path.read_bytes())
        staged_bin.chmod(0o755)
        (stage / LICENSE_NAME).write_bytes(license_path.read_bytes())
        (stage / INSTALL_NOTE_NAME).write_text(
            install_note(
                version, target, windows, app_bundle=app_bundle_path is not None
            ),
            encoding="utf-8",
        )
        staged_completions: list[tuple[Path, int]] = []
        if completions_dir is not None:
            scripts = sorted(p for p in completions_dir.iterdir() if p.is_file())
            if not scripts:
                raise SystemExit(
                    f"ERROR: no completion scripts under {completions_dir}"
                )
            comp_stage = stage / COMPLETIONS_DIR_NAME
            comp_stage.mkdir()
            for script in scripts:
                staged = comp_stage / script.name
                staged.write_bytes(script.read_bytes())
                staged_completions.append((staged, 0o644))

        entries = [
            (staged_bin, staged_bin.name, 0o755),
            (stage / LICENSE_NAME, LICENSE_NAME, 0o644),
            (stage / INSTALL_NOTE_NAME, INSTALL_NOTE_NAME, 0o644),
        ] + [
            (path, f"{COMPLETIONS_DIR_NAME}/{path.name}", 0o644)
            for path, _ in staged_completions
        ]
        archive = output_dir / archive_name(version, target)
        if windows:
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as zf:
                for member, arcname, mode in entries:
                    info = zipfile.ZipInfo(
                        f"{top}/{arcname}", date_time=(1980, 1, 1, 0, 0, 0)
                    )
                    info.external_attr = mode << 16
                    info.compress_type = zipfile.ZIP_DEFLATED
                    zf.writestr(info, member.read_bytes())
        else:

            def tar_info(member: Path, arcname: str, mode: int) -> tarfile.TarInfo:
                info = tarfile.TarInfo(f"{top}/{arcname}")
                info.size = member.stat().st_size
                info.mode = mode
                info.mtime = 0
                info.uid = 0
                info.gid = 0
                info.uname = ""
                info.gname = ""
                info.type = tarfile.REGTYPE
                return info

            with tarfile.open(archive, "w:gz") as tf:
                for member, arcname, mode in entries:
                    with member.open("rb") as data:
                        tf.addfile(tar_info(member, arcname, mode), data)
                if app_bundle_path is not None:
                    tf.add(
                        app_bundle_path, f"{top}/{APP_BUNDLE_NAME}", filter=normalize
                    )

    checksum = output_dir / checksum_name(version, target)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    checksum.write_text(f"{digest}  {archive.name}\n", encoding="utf-8")
    print(f"created {archive}")
    print(f"created {checksum}")
    return [archive, checksum]


def self_test() -> int:
    failures: list[str] = []

    def check(cond: bool, what: str) -> None:
        if not cond:
            failures.append(what)

    with tempfile.TemporaryDirectory(prefix="mux-pkg-test-") as tmp:
        root = Path(tmp)
        fake_bin = root / "par-mux-fake"
        fake_bin.write_bytes(b"#!/bin/sh\necho fake-par-mux\n")
        fake_bin.chmod(0o755)
        fake_license = root / "LICENSE"
        fake_license.write_text("MIT\n")
        fake_completions = root / "completions"
        fake_completions.mkdir()
        (fake_completions / "par-mux.bash").write_text("# bash\n")
        (fake_completions / "_par-mux").write_text("# zsh\n")
        out = root / "out"
        version = "9.9.9"

        for target in ("x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"):
            windows = target.endswith(WINDOWS_TARGET_SUFFIX)
            created = package(
                fake_bin, version, target, out, fake_license, fake_completions
            )
            check(len(created) == 2, f"{target}: expected 2 artifacts")
            archive = out / archive_name(version, target)
            check(archive.is_file(), f"{target}: archive missing")

            top = f"{BIN_NAME}-v{version}-{target}"
            bin_member = f"{top}/{BIN_NAME}.exe" if windows else f"{top}/{BIN_NAME}"
            if windows:
                with zipfile.ZipFile(archive) as zf:
                    names = zf.namelist()
                    check(bin_member in names, f"{target}: {bin_member} not in zip")
                    check(f"{top}/LICENSE" in names, f"{target}: LICENSE not in zip")
                    check(
                        f"{top}/{INSTALL_NOTE_NAME}" in names,
                        f"{target}: INSTALL.md not in zip",
                    )
                    check(
                        f"{top}/{COMPLETIONS_DIR_NAME}/par-mux.bash" in names,
                        f"{target}: completions not in zip",
                    )
                    check(
                        zf.getinfo(bin_member).external_attr >> 16 == 0o755,
                        f"{target}: zip exec bit not 0755",
                    )
            else:
                with tarfile.open(archive) as tf:
                    infos = {ti.name: ti for ti in tf.getmembers()}
                    check(bin_member in infos, f"{target}: {bin_member} not in tar")
                    check(f"{top}/LICENSE" in infos, f"{target}: LICENSE not in tar")
                    check(
                        f"{top}/{INSTALL_NOTE_NAME}" in infos,
                        f"{target}: INSTALL.md not in tar",
                    )
                    check(
                        infos[bin_member].mode == 0o755,
                        f"{target}: tar exec mode not 0755",
                    )
                    check(
                        f"{top}/{COMPLETIONS_DIR_NAME}/par-mux.bash" in infos,
                        f"{target}: completions not in tar",
                    )
                    check(
                        all(ti.mtime == 0 for ti in infos.values()),
                        f"{target}: mtimes not normalized",
                    )

            checksum = out / checksum_name(version, target)
            text = checksum.read_text(encoding="utf-8")
            expected = (
                f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n"
            )
            check(text == expected, f"{target}: checksum file mismatch")

        # A missing binary must fail loudly.
        try:
            package(
                root / "nope", version, "x86_64-unknown-linux-gnu", out, fake_license
            )
            failures.append("missing binary: package() did not exit")
        except SystemExit:
            pass

        # A macOS archive staging the app bundle: members, modes, dir entry.
        fake_bundle = root / "Par-mux.app"
        (fake_bundle / "Contents" / "MacOS").mkdir(parents=True)
        (fake_bundle / "Contents" / "Resources").mkdir()
        launcher = fake_bundle / "Contents" / "MacOS" / "Par-mux"
        launcher.write_bytes(b"launcher")
        launcher.chmod(0o755)
        (fake_bundle / "Contents" / "Info.plist").write_text("<plist/>")
        darwin_target = "aarch64-apple-darwin"
        package(
            fake_bin,
            version,
            darwin_target,
            out,
            fake_license,
            fake_completions,
            fake_bundle,
        )
        bundle_archive = out / archive_name(version, darwin_target)
        with tarfile.open(bundle_archive) as tf:
            infos = {ti.name: ti for ti in tf.getmembers()}
            bundle_top = f"{BIN_NAME}-v{version}-{darwin_target}"
            launcher_member = f"{bundle_top}/{APP_BUNDLE_NAME}/Contents/MacOS/Par-mux"
            check(launcher_member in infos, "bundle: launcher member missing")
            if launcher_member in infos:
                check(
                    infos[launcher_member].mode == 0o755,
                    "bundle: launcher mode not 0755",
                )
            plist_member = f"{bundle_top}/{APP_BUNDLE_NAME}/Contents/Info.plist"
            check(plist_member in infos, "bundle: Info.plist member missing")
            if plist_member in infos:
                check(
                    infos[plist_member].mode == 0o644,
                    "bundle: Info.plist mode not 0644",
                )
            resources_member = f"{bundle_top}/{APP_BUNDLE_NAME}/Contents/Resources"
            check(
                resources_member in infos and infos[resources_member].isdir(),
                "bundle: Resources dir entry missing",
            )
        note = install_note(version, darwin_target, False, app_bundle=True)
        check(APP_BUNDLE_NAME in note, "bundle: INSTALL.md omits the shim section")

        # Windows refuses --app-bundle.
        try:
            package(
                fake_bin,
                version,
                "x86_64-pc-windows-msvc",
                out,
                fake_license,
                fake_completions,
                fake_bundle,
            )
            failures.append("windows --app-bundle: package() did not exit")
        except SystemExit:
            pass

    if failures:
        for f in failures:
            print(f"SELF-TEST FAIL: {f}", file=sys.stderr)
        print(f"self-test: {len(failures)} failure(s)", file=sys.stderr)
        return 1
    print("self-test: all packaging checks passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Package the standalone par-mux release binaries."
    )
    parser.add_argument("--bin", type=Path, help="path to the built par-mux executable")
    parser.add_argument("--version", help="release version, e.g. 0.58.1")
    parser.add_argument(
        "--target", help="Rust target triple, e.g. aarch64-apple-darwin"
    )
    parser.add_argument("--output-dir", type=Path, default=Path("mux-release"))
    parser.add_argument(
        "--license",
        type=Path,
        default=Path(__file__).resolve().parent.parent / "LICENSE",
        help="license file to ship inside the archive",
    )
    parser.add_argument(
        "--completions-dir",
        type=Path,
        default=Path(__file__).resolve().parent.parent
        / "crates"
        / "par-mux"
        / "completions",
        help="completion scripts directory to ship inside the archive",
    )
    parser.add_argument(
        "--app-bundle",
        type=Path,
        default=None,
        help="macOS-only: .app bundle directory to stage inside the archive",
    )
    parser.add_argument(
        "--self-test", action="store_true", help="run the built-in checks"
    )
    args = parser.parse_args()

    if args.self_test:
        return self_test()
    if not (args.bin and args.version and args.target):
        parser.error("--bin, --version and --target are required without --self-test")
    package(
        args.bin,
        args.version,
        args.target,
        args.output_dir,
        args.license,
        args.completions_dir,
        args.app_bundle,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
