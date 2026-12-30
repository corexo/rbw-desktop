"""Compile an unsigned Fastwarden installer with a hash-pinned portable NSIS."""

import argparse
import hashlib
import os
import stat
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[2]
VERSION = '3.13'
ARCHIVE = f'nsis-{VERSION}.zip'
URL = f'https://downloads.sourceforge.net/project/nsis/NSIS%203/{VERSION}/{ARCHIVE}'
NSIS_SHA256 = 'ba63dffc4410ee89193e1cb5a41989991bd77c61068da17e3156d136b7b0b3d8'
INSTALLER = 'Fastwarden-Setup-Windows-x64.exe'


def digest(path):
    with path.open('rb') as binary:
        return hashlib.file_digest(binary, 'sha256').hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('payload', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--nsis-zip', type=Path, help='Use a local copy of the exact pinned archive')
    args = parser.parse_args()
    payload = args.payload.resolve(strict=True)
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    app_version = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['workspace']['package']['version']
    with tempfile.TemporaryDirectory(prefix='.fastwarden-build-', dir=output.parent) as temp:
        work = Path(temp)
        archive = args.nsis_zip.resolve(strict=True) if args.nsis_zip else work / ARCHIVE
        if not args.nsis_zip:
            subprocess.run(['curl.exe', '--fail', '--location', '--retry', '3', '--max-time', '120',
                            '--output', archive, URL], check=True, timeout=300)
        if digest(archive) != NSIS_SHA256:
            raise RuntimeError(f'NSIS archive SHA-256 mismatch: {archive}')
        with zipfile.ZipFile(archive) as release:
            release.extractall(work)
        compiler = work / f'nsis-{VERSION}' / 'makensis.exe'
        if os.name != 'nt':
            compiler.chmod(compiler.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

        def compile_installer(source, installer):
            subprocess.run([compiler, '/V3', '/WX', f'/DAppVersion={app_version}',
                            f'/DPayloadDir={source}', f'/DOutputFile={installer}',
                            Path(__file__).with_name('Fastwarden.nsi')], check=True, timeout=180)

        first = work / INSTALLER
        compile_installer(payload, first)
        # Check that neither staging path nor input timestamps affect packaging.
        copy = work / 'Second Payload'
        shutil.copytree(payload, copy, copy_function=shutil.copyfile)
        second = work / 'second-build.exe'
        compile_installer(copy, second)
        checksum = digest(first)
        if checksum != digest(second):
            raise RuntimeError('Installer bytes differ for identical payloads')
        first.replace(output / INSTALLER)
        (output / (INSTALLER + '.sha256')).write_text(f'{checksum}  {INSTALLER}\n', encoding='ascii', newline='\n')
        print(f'PASS identical installer SHA-256 from two independent staging paths: {checksum}', flush=True)


if __name__ == '__main__':
    main()
