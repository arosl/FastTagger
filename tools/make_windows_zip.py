#!/usr/bin/env python3
"""tools/make_windows_zip.py: write the Windows release asset (SPEC.md §18.2, §18.3).

Usage: python3 -I tools/make_windows_zip.py --binary FILE [--out DIR | --check-only]

  --binary FILE  the fasttagger.exe to pack: a release build for x86_64-pc-windows-msvc (or -gnu for a
                 look on another system), without the ui-test feature, signed when it is signed
  --out DIR      where the asset is written (default: target/windows). Nothing there is replaced.
  --check-only   only check the program (below), print the DLLs that it imports, and write nothing

It writes DIR/fasttagger-<version>-windows-x64.zip, with fasttagger.exe, LICENSE and
THIRD_PARTY_LICENSES at its top and nothing else, and DIR/fasttagger-<version>-windows-x64.zip.sha256
in the form of sha256sum's output. The version is the one of Cargo.toml's [workspace.package]. The
Scoop bucket and the winget manifests install this zip, and tools/package_manifests.sh checks the same
layout.

Before anything is written, the program is checked: a Windows program (PE) for x86-64, which imports
no DLL of the Visual C++ runtime (VCRUNTIME*, MSVCP*, MSVCR*, api-ms-win-crt-*: a clean Windows does
not have the redistributable, so such a program does not start there; .cargo/config.toml links the C
runtime statically), with the GUI subsystem that a release build has (a debug build opens a console),
and without the text "--photo-root", which only a test build (the ui-test feature) has. After the zip is written it is read
back: its names, its CRC checks and the bytes of its program.

Only the standard library (Python 3.11 or later, for tomllib), so it runs on the release runners and on
any development machine.

Exit: 0 written; 1 a check failed; 2 usage.
"""

import argparse
import hashlib
import os
import re
import struct
import sys
import tomllib
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROGRAM = "fasttagger.exe"
NOTICES = ["LICENSE", "THIRD_PARTY_LICENSES"]
# Only a build with the ui-test feature knows this option (crates/fasttagger/src/cli.rs).
TEST_BUILD_TEXT = b"--photo-root"
MACHINE_AMD64 = 0x8664
SUBSYSTEM_WINDOWS_GUI = 2
PE32_PLUS = 0x20B
# The DLLs of the Visual C++ runtime that a program built with the dynamic CRT imports: the
# redistributable (VCRUNTIME140.dll, MSVCP140.dll, older MSVCR120.dll) and the forwarders of the
# Universal CRT (api-ms-win-crt-*). msvcrt.dll, which the gnu target uses, is a part of Windows.
VC_RUNTIME = re.compile(r"(vcruntime\d.*|msvcp\d.*|msvcr\d.*|api-ms-win-crt-.*)\.dll", re.IGNORECASE)
IMPORT_DIRECTORY = 1
DELAY_IMPORT_DIRECTORY = 13


class Refused(Exception):
    """A check failed: the message says which."""


def imported_dlls(data, pe):
    """The names of the DLLs in the import table and the delay-import table of a PE32+ program.

    A table that points outside the file or its sections is refused, and so is a program that imports
    nothing: every Windows program imports at least KERNEL32.dll, so an empty list means the table was
    not read.
    """
    (sections,) = struct.unpack_from("<H", data, pe + 6)
    (optional_size,) = struct.unpack_from("<H", data, pe + 20)
    optional = pe + 24
    table = optional + optional_size
    if optional_size < 112 or table + 40 * sections > len(data):
        raise Refused("damaged PE headers (the section table is outside the file)")
    spans = []
    for index in range(sections):
        size, address, raw_size, raw_at = struct.unpack_from("<IIII", data, table + 40 * index + 8)
        spans.append((address, max(size, raw_size), raw_at, raw_size))

    def at(rva, length):
        """The file offset of `length` bytes at the address `rva`, which one section must hold."""
        for address, size, raw_at, raw_size in spans:
            if address <= rva and rva + length <= address + min(size, raw_size):
                offset = raw_at + rva - address
                if offset + length <= len(data):
                    return offset
        raise Refused(f"damaged import table (address 0x{rva:x} is in no section)")

    def name(rva):
        start = at(rva, 1)
        end = data.find(b"\0", start, start + 256)
        if end < 0:
            raise Refused(f"damaged import table (the DLL name at 0x{rva:x} has no end)")
        return data[start:end].decode("ascii", "replace")

    (directories,) = struct.unpack_from("<I", data, optional + 108)
    names = []
    for directory, entry_size, name_field in ((IMPORT_DIRECTORY, 20, 12), (DELAY_IMPORT_DIRECTORY, 32, 4)):
        if directory >= directories:
            continue
        if optional + 112 + 8 * directory + 8 > table:
            raise Refused("damaged PE headers (the data directories are outside the optional header)")
        (rva,) = struct.unpack_from("<I", data, optional + 112 + 8 * directory)
        if rva == 0:
            continue
        for index in range(4096):
            entry = at(rva + entry_size * index, entry_size)
            if data[entry : entry + entry_size] == bytes(entry_size):
                break
            (dll,) = struct.unpack_from("<I", data, entry + name_field)
            names.append(name(dll))
        else:
            raise Refused("damaged import table (no end after 4096 entries)")
    if not names:
        raise Refused("the program imports no DLL: its import table was not found")
    return names


def version():
    with open(os.path.join(ROOT, "Cargo.toml"), "rb") as manifest:
        return tomllib.load(manifest)["workspace"]["package"]["version"]


def check_program(data):
    """Refuses what is not a release build of fasttagger.exe for x86-64."""
    if data[:2] != b"MZ" or len(data) < 0x40:
        raise Refused("not a Windows program (no MZ header)")
    (pe,) = struct.unpack_from("<I", data, 0x3C)
    if pe + 24 + 70 > len(data) or data[pe : pe + 4] != b"PE\0\0":
        raise Refused("not a Windows program (no PE header)")
    (machine,) = struct.unpack_from("<H", data, pe + 4)
    if machine != MACHINE_AMD64:
        raise Refused(f"not an x86-64 program (machine 0x{machine:04x})")
    optional = pe + 24
    (magic,) = struct.unpack_from("<H", data, optional)
    (subsystem,) = struct.unpack_from("<H", data, optional + 68)
    if magic != PE32_PLUS:
        raise Refused(f"not a 64-bit program (optional header 0x{magic:x})")
    runtime = [name for name in imported_dlls(data, pe) if VC_RUNTIME.fullmatch(name)]
    if runtime:
        raise Refused(
            f"the program imports the Visual C++ runtime ({', '.join(runtime)}), which a clean Windows "
            "does not have: build it with -C target-feature=+crt-static (.cargo/config.toml)"
        )
    if subsystem != SUBSYSTEM_WINDOWS_GUI:
        raise Refused(f"not a release build: the subsystem is {subsystem}, a release build has the GUI subsystem (2)")
    if TEST_BUILD_TEXT in data:
        raise Refused(f"a test build: the program contains {TEST_BUILD_TEXT.decode()} (the ui-test feature)")


def write_zip(binary, zip_path):
    with zipfile.ZipFile(zip_path, "x", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        z.write(binary, PROGRAM)
        for name in NOTICES:
            z.write(os.path.join(ROOT, name), name)


def check_zip(zip_path, program_bytes):
    """Reads the zip back: the layout that the package manifests expect, and the program's bytes."""
    with zipfile.ZipFile(zip_path) as z:
        names = sorted(z.namelist())
        if names != sorted([PROGRAM, *NOTICES]):
            raise Refused(f"the zip holds {names}, not {PROGRAM}, LICENSE and THIRD_PARTY_LICENSES alone")
        damaged = z.testzip()
        if damaged is not None:
            raise Refused(f"the zip's {damaged} fails its CRC check")
        if z.read(PROGRAM) != program_bytes:
            raise Refused(f"the zip's {PROGRAM} is not the program that was given")


def main():
    parser = argparse.ArgumentParser(
        description="Write fasttagger-<version>-windows-x64.zip and its .sha256 (SPEC.md §18.2)."
    )
    parser.add_argument("--binary", required=True, help="the fasttagger.exe to pack")
    parser.add_argument("--out", default=os.path.join(ROOT, "target", "windows"), help="the folder of the asset")
    parser.add_argument("--check-only", action="store_true", help="check the program and write nothing")
    args = parser.parse_args()

    if args.check_only:
        try:
            with open(args.binary, "rb") as program:
                data = program.read()
            check_program(data)
            (pe,) = struct.unpack_from("<I", data, 0x3C)
            dlls = imported_dlls(data, pe)
        except (Refused, OSError) as error:
            print(f"make_windows_zip: {error}", file=sys.stderr)
            return 1
        listed = ", ".join(sorted({dll.lower() for dll in dlls}))
        print(f"make_windows_zip: {args.binary} passes the checks; it imports {listed}")
        return 0

    asset = f"fasttagger-{version()}-windows-x64.zip"
    zip_path = os.path.join(args.out, asset)
    sum_path = zip_path + ".sha256"
    try:
        with open(args.binary, "rb") as program:
            data = program.read()
        check_program(data)
        for path in (zip_path, sum_path):
            if os.path.lexists(path):
                raise Refused(f"{path} is there already; move it away or give another --out")
        os.makedirs(args.out, exist_ok=True)
        write_zip(args.binary, zip_path)
        check_zip(zip_path, data)
        with open(zip_path, "rb") as written:
            digest = hashlib.sha256(written.read()).hexdigest()
        with open(sum_path, "x", encoding="ascii", newline="\n") as line:
            line.write(f"{digest}  {asset}\n")
    except (Refused, OSError) as error:
        print(f"make_windows_zip: {error}", file=sys.stderr)
        return 1
    print(f"make_windows_zip: {zip_path}, SHA-256 {digest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
