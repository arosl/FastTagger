#!/usr/bin/env python3
"""tools/make_windows_zip_test.py: tests of the program checks of tools/make_windows_zip.py.

Usage: python3 -I tools/make_windows_zip_test.py

It makes small stand-in Windows programs (PE32+ headers, one section with an import table and a
delay-import table, no code) and checks that a program which imports the Visual C++ runtime is refused,
that one which imports only parts of Windows (as the gnu build does: msvcrt.dll) passes, and that a
damaged import table is refused, never passed. Nothing here needs Windows or a Windows build.
"""

import os
import struct
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import make_windows_zip as mwz

SECTION_RVA = 0x1000
SECTION_AT = 0x200


def program(imports=(), delayed=(), subsystem=mwz.SUBSYSTEM_WINDOWS_GUI, import_rva=None, terminate=True):
    """A PE32+ program for x86-64 whose import tables name `imports` and `delayed`."""
    body = bytearray()
    names_at = 20 * (len(imports) + 1) + 32 * (len(delayed) + 1)
    names = bytearray()

    def name_rva(dll):
        rva = SECTION_RVA + names_at + len(names)
        names.extend(dll.encode("ascii") + b"\0")
        return rva

    for dll in imports:
        body += struct.pack("<IIIII", 0, 0, 0, name_rva(dll), 0)
    # Without its zero entry, the import table runs on into the bytes after it.
    body += bytes(20) if terminate else b"\x01" * 20
    delay_rva = SECTION_RVA + len(body)
    for dll in delayed:
        body += struct.pack("<IIIIIIII", 1, name_rva(dll), 0, 0, 0, 0, 0, 0)
    body += bytes(32) if terminate else b"\x01" * 32
    body += names
    size = (len(body) + 0x1FF) & ~0x1FF
    body += (b"\0" if terminate else b"\x01") * (size - len(body))

    dos = bytearray(0x40)
    dos[0:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3C, 0x40)
    coff = b"PE\0\0" + struct.pack("<HHIIIHH", mwz.MACHINE_AMD64, 1, 0, 0, 0, 240, 0x22)
    optional = bytearray(240)
    struct.pack_into("<H", optional, 0, mwz.PE32_PLUS)
    struct.pack_into("<H", optional, 68, subsystem)
    struct.pack_into("<I", optional, 108, 16)
    if imports:
        rva = SECTION_RVA if import_rva is None else import_rva
        struct.pack_into("<II", optional, 112 + 8 * mwz.IMPORT_DIRECTORY, rva, 20 * (len(imports) + 1))
    if delayed:
        struct.pack_into("<II", optional, 112 + 8 * mwz.DELAY_IMPORT_DIRECTORY, delay_rva, 32 * (len(delayed) + 1))
    section = b".idata\0\0" + struct.pack("<IIIIIIHHI", len(body), SECTION_RVA, len(body), SECTION_AT, 0, 0, 0, 0, 0xC0000040)
    headers = bytes(dos) + coff + bytes(optional) + section
    return headers + bytes(SECTION_AT - len(headers)) + bytes(body)


WINDOWS_PARTS = ["KERNEL32.dll", "ntdll.dll", "msvcrt.dll", "USER32.dll", "api-ms-win-core-synch-l1-2-0.dll"]


class ProgramChecks(unittest.TestCase):
    def refused(self, data, text):
        with self.assertRaises(mwz.Refused) as caught:
            mwz.check_program(data)
        self.assertIn(text, str(caught.exception))

    def test_the_tables_are_read(self):
        data = program(WINDOWS_PARTS, ["dwmapi.dll"])
        self.assertEqual(mwz.imported_dlls(data, 0x40), [*WINDOWS_PARTS, "dwmapi.dll"])

    def test_a_program_of_windows_parts_passes(self):
        mwz.check_program(program(WINDOWS_PARTS, ["dwmapi.dll"]))

    def test_the_visual_cpp_runtime_is_refused(self):
        for dll in [
            "VCRUNTIME140.dll",
            "vcruntime140_1.dll",
            "MSVCP140.dll",
            "msvcp140_atomic_wait.dll",
            "MSVCR120.dll",
            "api-ms-win-crt-runtime-l1-1-0.dll",
            "API-MS-WIN-CRT-HEAP-L1-1-0.DLL",
        ]:
            with self.subTest(dll=dll):
                self.refused(program([*WINDOWS_PARTS, dll]), dll)
                self.refused(program(WINDOWS_PARTS, [dll]), dll)

    def test_the_runtime_is_refused_before_the_subsystem(self):
        # A console program that imports the runtime is refused for the runtime: the first fault
        # named is the one that keeps the program from starting.
        self.refused(program(["KERNEL32.dll", "VCRUNTIME140.dll"], subsystem=3), "Visual C++ runtime")

    def test_names_close_to_the_runtime_pass(self):
        mwz.check_program(program(["KERNEL32.dll", "msvcrt.dll", "api-ms-win-core-crt-l1-1-0.dll", "ucrtbase.dll"]))

    def test_no_import_table_is_refused(self):
        self.refused(program(), "imports no DLL")

    def test_a_table_outside_the_sections_is_refused(self):
        self.refused(program(WINDOWS_PARTS, import_rva=0x9000), "in no section")

    def test_a_table_without_an_end_is_refused(self):
        self.refused(program(["KERNEL32.dll"], terminate=False), "damaged import table")

    def test_a_cut_program_is_refused(self):
        data = program([*WINDOWS_PARTS, "VCRUNTIME140.dll"])
        for length in range(0x40, len(data), 7):
            with self.subTest(length=length):
                with self.assertRaises(mwz.Refused):
                    mwz.check_program(data[:length])


class CheckOnly(unittest.TestCase):
    def run_check(self, data):
        with tempfile.TemporaryDirectory(prefix="make_windows_zip_test_") as folder:
            path = os.path.join(folder, "fasttagger.exe")
            with open(path, "wb") as out:
                out.write(data)
            done = subprocess.run(
                [sys.executable, "-I", mwz.__file__, "--binary", path, "--check-only", "--out", os.path.join(folder, "out")],
                capture_output=True,
                text=True,
                check=False,
                timeout=60,
            )
            self.assertFalse(os.path.exists(os.path.join(folder, "out")), "--check-only wrote a folder")
            return done

    def test_check_only_passes_and_writes_nothing(self):
        done = self.run_check(program(WINDOWS_PARTS))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("msvcrt.dll", done.stdout)

    def test_check_only_refuses_the_runtime(self):
        done = self.run_check(program([*WINDOWS_PARTS, "VCRUNTIME140.dll"]))
        self.assertEqual(done.returncode, 1)
        self.assertIn("VCRUNTIME140.dll", done.stderr)


if __name__ == "__main__":
    unittest.main()
