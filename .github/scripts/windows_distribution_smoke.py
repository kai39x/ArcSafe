"""Verify a Windows release, then exercise its portable and installed CLIs."""

import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import winreg
import zipfile

from package_windows import BINARY_NAMES, MANIFEST, PACKAGE_NAME, digest

MENU = r"Software\Classes\SystemFileAssociations\.zip\shell\ArcSafe.Archive"
EXTRACT_VERBS = {
    "04.Here": ("Extract here", "here-review"),
    "05.Folder": ("Extract to folder…", "folder"),
    "06.HereKeepArchive": ("Extract here (keep archive)", "here-keep"),
}


def registry_value(path, name):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path) as key:
            return winreg.QueryValueEx(key, name)[0]
    except FileNotFoundError:
        return None


def explorer_menu():
    if registry_value(MENU, "MUIVerb") is None:
        return None
    return {
        verb: (registry_value(rf"{MENU}\shell\{verb}", "MUIVerb"),
               registry_value(rf"{MENU}\shell\{verb}\command", ""))
        for verb in ("01.Check", *EXTRACT_VERBS)
    }


def msi_property(api, path, name):
    database = wintypes.UINT()
    result = api.MsiOpenDatabaseW(str(path), None, ctypes.byref(database))
    if result:
        raise ctypes.WinError(result)
    view = wintypes.UINT()
    row = wintypes.UINT()
    try:
        sql = f"SELECT Value FROM Property WHERE Property = '{name}'"
        result = api.MsiDatabaseOpenViewW(database, sql, ctypes.byref(view))
        if not result:
            result = api.MsiViewExecute(view, 0)
        if not result:
            result = api.MsiViewFetch(view, ctypes.byref(row))
        if result:
            raise ctypes.WinError(result)
        buffer = ctypes.create_unicode_buffer(256)
        size = wintypes.DWORD(len(buffer))
        result = api.MsiRecordGetStringW(row, 1, buffer, ctypes.byref(size))
        if result:
            raise ctypes.WinError(result)
        return buffer.value
    finally:
        for handle in (row, view, database):
            if handle.value:
                api.MsiCloseHandle(handle)


def check_safe(cli, root):
    root.mkdir()
    archive = root / "fixture with spaces.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as bundle:
        bundle.writestr("nested/hello.txt", b"ArcSafe distribution smoke test")
    before = digest(archive)
    output = root / "unpacked"
    subprocess.run([cli, "extract", archive, "-o", output], check=True)
    assert (output / "nested/hello.txt").read_bytes() == b"ArcSafe distribution smoke test"
    assert digest(archive) == before


def msiexec(log, *args, install_dir=None):
    tool = Path(os.environ["SystemRoot"]) / "System32/msiexec.exe"
    command = subprocess.list2cmdline([str(tool), *(str(arg) for arg in args),
                                       "/qn", "/norestart", "/L*v", str(log)])
    if install_dir is not None:
        # Windows Installer expects quotes around the property value alone.
        command += f' INSTALLFOLDER="{install_dir}"'
    result = subprocess.run(
        command, executable=tool, timeout=180
    )
    if result.returncode:
        if log.exists():
            data = log.read_bytes()
            encoding = "utf-16" if data.startswith(b"\xff\xfe") else "utf-8"
            print("\n".join(data.decode(encoding, "replace").splitlines()[-55:]))
        raise RuntimeError(f"Windows Installer exit code {result.returncode}")


def verify_release(folder):
    installer = folder / f"{PACKAGE_NAME}.msi"
    archive = folder / f"{PACKAGE_NAME}.zip"
    manifest = dict(
        reversed(line.split("  ", 1))
        for line in (folder / MANIFEST).read_text(encoding="ascii").splitlines()
    )
    assert set(manifest) == {installer.name, archive.name, *BINARY_NAMES}
    for name, expected in manifest.items():
        assert digest(folder / name) == expected, name

    api = ctypes.WinDLL("msi")
    product = msi_property(api, installer, "ProductCode")
    upgrade = msi_property(api, installer, "UpgradeCode")
    related = ctypes.create_unicode_buffer(39)
    result = api.MsiEnumRelatedProductsW(upgrade, 0, 0, related)
    if result == 0:
        raise RuntimeError("Use a clean Windows account to test the MSI. ArcSafe is already installed.")
    if result != 259:  # ERROR_NO_MORE_ITEMS
        raise ctypes.WinError(result)

    with tempfile.TemporaryDirectory(prefix="arcsafe-distribution-") as folder_name:
        root = Path(folder_name)
        portable = root / "portable"
        portable.mkdir()
        with zipfile.ZipFile(archive) as bundle:
            for name in BINARY_NAMES:
                (portable / name).write_bytes(bundle.read(name))
                assert digest(portable / name) == manifest[name], name
        check_safe(portable / "arcsafe.exe", root / "portable sample")

        installed = root / "ArcSafe installed"
        menu_before = explorer_menu()
        try:
            msiexec(root / "install.log", "/i", installer, install_dir=installed)
            for name in BINARY_NAMES:
                assert digest(installed / name) == manifest[name], name
            check_safe(installed / "arcsafe.exe", root / "installed sample")
            menu = explorer_menu()
            if menu_before is None:
                assert menu is not None, "MSI did not register the ArcSafe menu under HKCU"
                for verb, (label, action) in EXTRACT_VERBS.items():
                    assert menu[verb] == (label, f'"{installed / "arcsafe-gui.exe"}" --explorer {action} "%1"')
            else:
                assert menu == menu_before, "MSI replaced an existing Explorer registration"
        finally:
            if api.MsiQueryProductStateW(product) == 5:  # INSTALLSTATE_DEFAULT
                msiexec(root / "uninstall.log", "/x", product)
        assert not any((installed / name).exists() for name in BINARY_NAMES)
        assert explorer_menu() == menu_before, "MSI removal changed the previous Explorer registration"
    print("SHA-256, portable Safe extraction, per-user MSI and Explorer menu lifecycle passed.")


if __name__ == "__main__":
    verify_release(Path(sys.argv[1]).resolve())
