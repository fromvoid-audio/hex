#!/usr/bin/env python3
"""Operator builder for arm64 macOS persistent isolated CLAP helper & never-fork fixtures."""
import argparse
import hashlib
import json
import os
import platform
import shlex
import subprocess
from pathlib import Path

PIN = '195b42a004144fab0b3cf95e9c067187d15365b7'
NATIVE = Path(__file__).resolve().parent
REPO = NATIVE.parents[2]
PERSISTENT_SOURCE = [
    'persistent_helper.cpp',
    'persistent/protocol.hpp',
    'persistent/host.hpp',
    'persistent/audio_worker.hpp',
    'persistent/session.hpp',
    'persistent/lifecycle_ops.hpp',
    'persistent/dsp_ops.hpp',
    'persistent/gui_ops.hpp',
    'offline_wire.hpp',
    '../../hex-scan-supervisor/native/offline_wire_base.hpp',
    'delay_wire.hpp',
    'processing_fixture.cpp',
    'midi_fixture.cpp',
    'delay_fixture.cpp',
    'gui_fixture.cpp',
    'platform_identity.hpp',
    'macos_runtime.hpp',
]

# Strictly never-fork controlled fixture inventory (no *-descendant modes).
GAIN_MODES = [
    ('process', 0),
    ('process-hang', 1),
    ('process-crash', 2),
    ('process-nonfinite', 3),
    ('process-error', 4),
    ('instance-init-fail', 6),
    ('state-fail', 7),
    ('bus-refuse', 8),
    ('restart', 9),
    ('sleep', 10),
    ('tail', 11),
]

MIDI_MODES = [
    ('midi', 0),
    ('midi-sleep', 1),
    ('midi-error', 2),
    ('midi-crash', 3),
    ('midi-hang', 4),
    ('midi-rescan', 6),
    ('midi-bad-port', 7),
    ('midi-bad-output', 8),
    ('midi-unsorted-output', 9),
    ('midi-state-fail', 13),
]

DELAY_MODES = [
    ('delay-0', 0, 0),
    ('delay-1', 0, 1),
    ('delay-16', 0, 16),
    ('delay-32', 0, 32),
    ('delay-drift', 3, 16),
    ('delay-restart', 4, 16),
    ('delay-infinite-tail', 5, 16),
    ('delay-shrink-tail', 6, 16),
    ('delay-late-error', 7, 16),
    ('delay-drain-hang', 8, 16),
    ('delay-drain-crash', 9, 16),
    ('delay-late-nonfinite', 11, 16),
]

GUI_MODES = [
    ('gui-cocoa', 0),
    ('gui-unsupported-api', 1),
    ('gui-bad-size', 2),
    ('gui-callback-after-destroy', 3),
    ('gui-crash-on-show', 4),
    ('gui-host-resize-and-close', 5),
]


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def source_hash(names: list[str]) -> str:
    h = hashlib.sha256()
    for name in names:
        h.update(name.encode() + b'\0' + (NATIVE / name).read_bytes() + b'\0')
    return h.hexdigest()


def query(args: list[str], cwd=None, env=None) -> str:
    return subprocess.check_output(args, cwd=cwd, env=env, text=True, timeout=15).strip()


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--sdk', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--llvm-notice', type=Path, required=True)
    p.add_argument('--apple-sdk-notice', type=Path, required=True)
    p.add_argument('--llvm-origin', required=True)
    p.add_argument('--apple-sdk-origin', required=True)
    p.add_argument(
        '--exclusive-artifact-custody',
        action='store_true',
        help='operator attests sole custody during build and every later run',
    )
    p.add_argument(
        '--allow-dirty',
        action='store_true',
        help='allow building from an uncommitted working tree during local verification',
    )
    a = p.parse_args()

    if not a.exclusive_artifact_custody:
        raise SystemExit('Exclusive ORIGINAL artifact custody prerequisite not attested')
    if platform.system() != 'Darwin' or platform.machine() != 'arm64':
        raise SystemExit('Actual arm64 Mac required; no translated/foreign admission')
    if not a.allow_dirty and query(['git', 'status', '--porcelain'], REPO):
        raise SystemExit('Exact clean committed source required (or pass --allow-dirty)')
    tree = query(['git', 'rev-parse', 'HEAD^{tree}'], REPO)

    sdk = a.sdk.resolve(strict=True)
    out = a.output.resolve()
    if out.exists() or out.is_relative_to(REPO) or out.is_relative_to(sdk):
        raise SystemExit('New operator artifact directory outside source/SDK required')
    if (
        query(['git', 'rev-parse', 'HEAD'], sdk) != PIN
        or query(['git', 'status', '--porcelain', '--untracked-files=no'], sdk)
    ):
        raise SystemExit('CLAP pin/source refused')
    if (sdk / 'LICENSE').read_bytes() != (NATIVE / 'CLAP-LICENSE.txt').read_bytes():
        raise SystemExit('CLAP notice changed')

    clang = Path(query(['xcrun', '--find', 'clang++'])).resolve(strict=True)
    sysroot = Path(query(['xcrun', '--sdk', 'macosx', '--show-sdk-path'])).resolve(strict=True)
    toolroot = clang.parents[2]
    for path in [REPO, sdk, out, sysroot, toolroot]:
        if ':' in str(path):
            raise SystemExit('Colon path unsupported in depfile audit')

    notices = {}
    for name, path, origin in [
        ('clap', sdk / 'LICENSE', 'https://github.com/free-audio/clap'),
        ('llvm-libcxx', a.llvm_notice, a.llvm_origin),
        ('apple-sdk', a.apple_sdk_notice, a.apple_sdk_origin),
    ]:
        resolved = path.resolve(strict=True)
        if not resolved.is_file() or resolved.stat().st_size > 512 * 1024 or not origin or len(origin) > 1024:
            raise SystemExit('Explicit operator-audited notice required (<= 512 KiB)')
        notices[name] = (resolved, origin)

    out.mkdir(parents=True, mode=0o700)
    if out.stat().st_mode & 0o022:
        raise SystemExit('Operator artifact root must not be group/other writable')

    commands = [
        {
            'operation': 'operator-custody-attestation',
            'contract': 'exclusive-original-readonly-v1',
            'scope': 'persistent-isolated-clap-never-fork-v1',
        }
    ]
    closure: dict[str, str] = {}
    modules: list[dict[str, str]] = []
    helpers: dict[str, str] = {}
    runtimes: dict[str, object] = {}

    def build(source: str, binary: str, flags: list[str]) -> str:
        target = out / binary
        dep = out / (binary + '.d')
        cmd = [
            str(clang),
            '--driver-mode=g++',
            '-std=c++17',
            '-O2',
            '-Wall',
            '-Wextra',
            '-Werror',
            '-arch',
            'arm64',
            '-isysroot',
            str(sysroot),
            '-I' + str(sdk / 'include'),
            '-MD',
            '-MF',
            str(dep),
            str(NATIVE / source),
            '-o',
            str(target),
        ] + flags
        log = out / (binary + '.build.log')
        with log.open('wb') as stream:
            r = subprocess.run(cmd, stdout=stream, stderr=subprocess.STDOUT, timeout=60)
        commands.append({'argv': cmd, 'exit_code': r.returncode, 'log_sha256': sha(log)})
        (out / 'build-commands.json').write_text(json.dumps(commands, indent=2) + '\n')
        if r.returncode:
            raise SystemExit(f'Strict native build failed ({binary}): {log}\n{log.read_text(errors="replace")}')
        for name in shlex.split(dep.read_text().replace('\\\n', ' ').split(':', 1)[1]):
            dep_path = Path(name).resolve(strict=True)
            for prefix, root in [
                ('clap', sdk),
                ('native', NATIVE),
                ('supervisor', REPO / 'crates' / 'hex-scan-supervisor' / 'native'),
                ('apple-sdk', sysroot),
                ('apple-toolchain', toolroot),
            ]:
                if dep_path.is_relative_to(root):
                    closure[prefix + '/' + str(dep_path.relative_to(root))] = sha(dep_path)
                    break
            else:
                raise SystemExit('Unreviewed build closure input: ' + str(dep_path))
        for index, args in enumerate(
            [
                ['xcrun', 'otool', '-L', str(target)],
                ['xcrun', 'otool', '-l', str(target)],
                ['/usr/bin/file', str(target)],
            ]
        ):
            ilog = out / f'{binary}.identity-{index}.inspect.log'
            with ilog.open('wb') as stream:
                r = subprocess.run(args, stdout=stream, stderr=subprocess.STDOUT, timeout=10)
            commands.append({'argv': args, 'exit_code': r.returncode, 'log_sha256': sha(ilog)})
            if r.returncode:
                raise SystemExit('Native image inspection failed')
        return sha(target)

    helpers['hex-clap-persistent-helper'] = build(
        'persistent_helper.cpp', 'hex-clap-persistent-helper', ['-pthread']
    )

    for name, mode in GAIN_MODES:
        digest = build(
            'processing_fixture.cpp',
            name + '.clap',
            ['-dynamiclib', '-Wl,-undefined,error', '-pthread', f'-DFIXTURE_MODE={mode}'],
        )
        modules.append({'name': name, 'binary': name + '.clap', 'sha256': digest})

    for name, mode in MIDI_MODES:
        digest = build(
            'midi_fixture.cpp',
            name + '.clap',
            ['-dynamiclib', '-Wl,-undefined,error', '-pthread', f'-DFIXTURE_MODE={mode}',
             '-DHEX_PERSISTENT_HOST'],
        )
        modules.append({'name': name, 'binary': name + '.clap', 'sha256': digest})

    for name, mode, delay in DELAY_MODES:
        digest = build(
            'delay_fixture.cpp',
            name + '.clap',
            [
                '-dynamiclib',
                '-Wl,-undefined,error',
                '-pthread',
                f'-DFIXTURE_MODE={mode}',
                f'-DFIXTURE_DELAY={delay}',
            ],
        )
        modules.append({'name': name, 'binary': name + '.clap', 'sha256': digest})

    for name, mode in GUI_MODES:
        digest = build(
            'gui_fixture.cpp',
            name + '.clap',
            ['-dynamiclib', '-Wl,-undefined,error', '-pthread', f'-DFIXTURE_MODE={mode}'],
        )
        modules.append({'name': name, 'binary': name + '.clap', 'sha256': digest})

    args = [str(out / 'hex-clap-persistent-helper'), '--runtime-identity']
    raw = query(args, env={'LANG': 'C'})
    identity = json.loads(raw)
    if identity.get('kind') != 'loaded-image-uuid-v1' or identity.get('shared_cache_uuid') is not None:
        raise SystemExit('Runtime identity unavailable')
    runtimes['hex-clap-persistent-helper'] = identity
    commands.append(
        {
            'argv': args,
            'exit_code': 0,
            'identity_sha256': hashlib.sha256(raw.encode()).hexdigest(),
        }
    )

    retained = {}
    for name, (npath, origin) in notices.items():
        nfile = f'notice-{name}.txt'
        (out / nfile).write_bytes(npath.read_bytes())
        retained[name] = {'file': nfile, 'sha256': sha(out / nfile), 'origin': origin}

    if (
        query(['git', 'status', '--porcelain', '--untracked-files=no'], sdk)
        or query(['git', 'rev-parse', 'HEAD'], sdk) != PIN
    ):
        raise SystemExit('SDK changed during build')

    commands_file = out / 'build-commands.json'
    commands_file.write_text(json.dumps(commands, indent=2) + '\n')

    receipt = {
        'version': 1,
        'scope': 'trusted-persistent-never-fork-v1',
        'platform': 'macos-arm64',
        'sdk': PIN,
        'source_tree': tree,
        'persistent_source_sha256': source_hash(PERSISTENT_SOURCE),
        'owner_uid': os.getuid(),
        'fixture_root': str(out),
        'compiler': str(clang),
        'compiler_version': query([str(clang), '--version']),
        'compiler_sha256': sha(clang),
        'apple_sdk_path': str(sysroot),
        'apple_sdk_version': query(['xcrun', '--sdk', 'macosx', '--show-sdk-version']),
        'build_commands_sha256': sha(commands_file),
        'build_closure': closure,
        'notices': retained,
        'helpers': helpers,
        'modules': modules,
        'runtimes': runtimes,
    }
    receipt_file = out / 'controlled-persistent-darwin.json'
    receipt_file.write_text(json.dumps(receipt, indent=2) + '\n')

    for path in out.iterdir():
        if not path.is_file() or path.is_symlink():
            raise SystemExit('Flat original artifact seal refused')
        path.chmod(0o500 if path.name in helpers else 0o400)
    out.chmod(0o500)

    print('Persistent operator artifact root:', out)
    print('Receipt SHA256:', sha(receipt_file))
    print('Modules built:', len(modules))


if __name__ == '__main__':
    main()
