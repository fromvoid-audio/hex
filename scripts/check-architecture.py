#!/usr/bin/env python3
"""Check declared crate boundaries through Cargo metadata; no native build needed."""
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
ALLOWED = {
    'hex-mts': {'hex-tuning'},
    'hex-tuning': set(),
    'hex-dsp': set(),
    # Zero-dependency PCM frame/buffer contracts and audio container header metadata scanner.
    'hex-pcm': set(),
    'hex-midi': set(),
    # Lock-free live MIDI/keyboard/audition input queues and activation clocks; no DSP, UI, or device I/O.
    'hex-live-input': set(),
    # Standalone scanner executables share one Linux child supervisor; no library
    # or host may depend on it because it owns process-wide child disposition.
    'hex-scan-supervisor': set(),
    'hex-clap-scan': {'hex-scan-supervisor'},
    'hex-plugin-scan': {'hex-scan-supervisor'},
    # Live macOS VST3 ordinary-instance worker sources & provenance; no scanner dependency.
    'hex-plugin-worker': {'hex-scan-supervisor'},
    'hex-plugin-catalog': {'hex-plugin-scan', 'hex-clap-scan'},
    'hex-plugin-state': {'hex-lattice-contract'},
    # The macOS arm64 host uses only the isolated CLAP session supervisor, never Linux scanner process setup.
    'hex-plugin-host': {'hex-clap-scan', 'hex-plugin-worker', 'hex-plugin-state', 'hex-lattice-contract'},
    'hex-diagnostics': set(),
    # Redacted issue/bug report envelopes, atomic offline outbox and intake transport.
    'hex-report': {'hex-diagnostics'},
    # Verbatim span markup and lowercase normalization shared by storage and UI theme.
    'hex-text': set(),
    'hex-lattice-contract': set(),
    'hex-project': {'hex-lattice-contract', 'hex-plugin-state', 'hex-tuning'},
    'hex-lattice': {'hex-lattice-contract', 'hex-dsp', 'hex-tuning'},
    'hex-devices': {'hex-lattice', 'hex-lattice-contract', 'hex-dsp'},
    # Generic installed `.hexdevice` C ABI host adapters; owns the narrow `hex-device-abi` edge.
    'hex-device-packages': {'hex-lattice', 'hex-lattice-contract'},
    'hex-media': {'hex-pcm', 'hex-project'},
    'hex-storage': {'hex-project', 'hex-text', 'hex-lattice-contract', 'hex-tuning', 'hex-plugin-state'},
    # Control-side admission publishes validated devices through the safe package adapter.
    'hex-session': {'hex-device-packages', 'hex-tuning', 'hex-project', 'hex-media', 'hex-devices', 'hex-live-input', 'hex-engine', 'hex-storage', 'hex-export', 'hex-preferences', 'hex-lattice-contract', 'hex-plugin-state'},
    'hex-warp': {'hex-dsp'},
    'hex-engine': {'hex-pcm', 'hex-warp', 'hex-project', 'hex-devices', 'hex-live-input', 'hex-lattice', 'hex-lattice-contract'},
    'hex-stream': {'hex-engine', 'hex-media', 'hex-project', 'hex-storage', 'hex-warp'},
    'hex-export': {'hex-dsp', 'hex-engine', 'hex-media'},
    'hex-library': {'hex-pcm'},
    'hex-preferences': {'hex-diagnostics'},
    'hex-widgets': set(),
    # Pure GPUI-free UI geometry, viewport, musical time, MIDI/section/EQ models, and display-handoff state math.
    'hex-ui-model': {'hex-project', 'hex-devices'},
    # Reusable product-themed GPUI chrome, fonts, assets, meters, EQ display adapters, and section surfaces shared by hex-ui and hex-sandbox.
    'hex-ui-kit': {'hex-preferences', 'hex-project', 'hex-text', 'hex-ui-model', 'hex-widgets'},
    # Disposable native preview mounts the production UI owners via Cargo edges, without audio/session.
    'hex-sandbox': {'hex-devices', 'hex-preferences', 'hex-project', 'hex-ui-model', 'hex-ui-kit', 'hex-widgets'},
    # Concrete catalog/pair custody and control disposal, never an engine->stream edge.
    'hex-audio': {'hex-dsp', 'hex-live-input', 'hex-engine', 'hex-stream', 'hex-plugin-host', 'hex-plugin-state', 'hex-plugin-worker', 'hex-lattice', 'hex-lattice-contract'},
    # GPUI-free desktop-to-editor audio readiness and publication contract.
    'hex-editor-backend': {'hex-audio', 'hex-engine', 'hex-session', 'hex-lattice-contract'},
    'hex-ui': {'hex-devices', 'hex-plugin-catalog', 'hex-mts', 'hex-tuning', 'hex-midi', 'hex-live-input', 'hex-diagnostics', 'hex-report', 'hex-engine', 'hex-audio', 'hex-session', 'hex-project', 'hex-library', 'hex-preferences', 'hex-lattice-contract', 'hex-editor-backend', 'hex-ui-model', 'hex-ui-kit', 'hex-widgets'},
    # Native desktop audio host-adapter boundary: injects the Session sink and
    # binds neutral source facts to actual audio/stream/export constructor custody;
    # no GPUI, update supervision, or crash-report transport.
    'hex-native-audio': {'hex-diagnostics', 'hex-editor-backend', 'hex-audio', 'hex-engine', 'hex-session', 'hex-stream', 'hex-media', 'hex-export', 'hex-plugin-catalog', 'hex-preferences'},
    # Thin desktop shell: composes the GPUI app, native audio backend, MIDI/MTS
    # workers, update supervision, and crash-report worker.
    'hex-desktop': {'hex-native-audio', 'hex-mts', 'hex-midi', 'hex-diagnostics', 'hex-report', 'hex-ui', 'hex-audio'},
    'hex-cli': {'hex-devices', 'hex-engine', 'hex-project', 'hex-media', 'hex-storage', 'hex-export'},
}
# These narrow test-only edges exercise canonical publication and prepared
# mutable-instrument fixtures. They do not grant production audio/export code
# ownership of editing or device implementations.
DEV_ALLOWED = {
    # Worker/key-handler/native gallery fixtures and complete EQ upgrade codec round trips.
    # Storage is test-only; production UI continues through Session save commands.
    'hex-ui': {'hex-media', 'hex-storage'},
    'hex-engine': {'hex-tuning'},
    'hex-session': {'hex-tuning'},
    # Actual Session -> native adapter fixtures, never a production editor model.
    'hex-native-audio': {'hex-devices', 'hex-live-input', 'hex-midi', 'hex-project', 'hex-tuning', 'hex-storage', 'hex-plugin-state'},
    # Rendered GPUI UI, stream-export, and opt-in VST3 integration fixtures.
    # The VST3 target includes the native adapter's test source and its event contract.
    'hex-desktop': {'hex-devices', 'hex-editor-backend', 'hex-engine', 'hex-export', 'hex-live-input', 'hex-media', 'hex-plugin-catalog', 'hex-preferences', 'hex-project', 'hex-session', 'hex-stream', 'hex-tuning', 'hex-storage', 'hex-plugin-state'},
    'hex-stream': {'hex-devices'},
    # Actual provider/pair callback allocation probes; never a production edge.
    'hex-audio': {'hex-project', 'hex-storage', 'hex-lattice-contract', 'hex-lattice', 'hex-media', 'hex-tuning', 'hex-devices', 'hex-device-packages', 'hex-plugin-worker', 'hex-plugin-state'},
    # Listening fixtures author real effect parameters and reopen the exported project.
    'hex-export': {'hex-project', 'hex-lattice-contract', 'hex-lattice', 'hex-tuning', 'hex-devices', 'hex-storage'},
}
BOUNDARIES = {'mts-esp-master-adapter': {'hex-mts'}, 'hex-shm-ring': {'hex-plugin-host'}, 'hex-device-abi': {'hex-device-packages'}, 'libloading': set(), 'coremidi': {'hex-midi'}, 'gpui': {'hex-ui', 'hex-ui-kit', 'hex-desktop', 'hex-widgets', 'hex-sandbox'},
              'gpui_platform': {'hex-ui', 'hex-ui-kit', 'hex-desktop', 'hex-widgets', 'hex-sandbox'},
              'cpal': {'hex-audio'}, 'rtrb': {'hex-audio', 'hex-stream', 'hex-plugin-host'},
              # Safe macOS joining-transport scheduling, never callback calls.
              'qos-threads': {'hex-audio'},
              # Source/scanner identities, automation draft integrity and bounded
              # control-side hashes of retained PCM and selected desktop update receipts; never callback DSP.
              'sha2': {'hex-export', 'hex-storage', 'hex-media', 'hex-engine', 'hex-plugin-scan', 'hex-plugin-worker', 'hex-clap-scan', 'hex-scan-supervisor', 'hex-desktop'},
              # Standalone scanner supervisor child disposition and CLI export SIGINT/SIGTERM cancel.
              'signal-hook': {'hex-scan-supervisor', 'hex-cli'},
              # Signal only the owned local-update helper group on desktop control workers.
              'nix': {'hex-desktop'},
              # Safe publication/standalone child ownership; host event-only socket readiness.
              'rustix': {'hex-export', 'hex-storage', 'hex-plugin-scan', 'hex-clap-scan', 'hex-scan-supervisor', 'hex-plugin-host', 'hex-plugin-catalog'},
              # Advisory document/catalog and desktop update-lifetime locks stay on control boundaries.
              'fs2': {'hex-storage', 'hex-plugin-catalog', 'hex-desktop'}}
# Build-only hash checks of observed pinned rtrb constructor files. This does
# not permit cryptography or a new dependency on the stream runtime path.
BUILD_BOUNDARIES = {'sha2': {'hex-stream'}}
metadata = json.loads(subprocess.check_output(
    ['cargo', 'metadata', '--format-version', '1', '--no-deps'], cwd=ROOT))
packages = {p['name']: p for p in metadata['packages'] if p['id'] in metadata['workspace_members']}
errors = []
for name, package in packages.items():
    if name not in ALLOWED:
        errors.append(f'{name}: register a purpose and dependency policy before adding this crate')
        continue
    # Ownership belongs beside the implementation, not in a parallel README.
    entry = Path(package['manifest_path']).parent / 'src' / 'lib.rs'
    if not entry.exists():
        entry = entry.with_name('main.rs')
    content = entry.read_text() if entry.exists() else ''
    documentation = '\n'.join(line[3:].lstrip() for line in content.splitlines()
                              if line.startswith('//!'))
    for heading in ('# Purpose', '# Dependencies', '# Does not own'):
        sections = documentation.split(heading, 1)
        body = sections[1].split('\n# ', 1)[0].strip() if len(sections) == 2 else ''
        if not body:
            errors.append(f'{name}: crate doc comments must define {heading}')
    for dep in package['dependencies']:
        target = dep['name']
        if target == 'rustix' and 'process' in dep.get('features', []) and name not in {'hex-plugin-scan', 'hex-clap-scan', 'hex-scan-supervisor'}:
            errors.append(f'{name}: rustix process APIs belong only to the scanner supervisor')
        if target == 'allocation-counter' and (name not in {'hex-audio', 'hex-stream', 'hex-native-audio', 'hex-desktop', 'hex-plugin-host'} or dep['kind'] != 'dev'):
            errors.append(f'{name}: allocation-counter is allowed only for audio/stream/desktop/copied-host dev probes')
        allowed = ALLOWED[name]
        if dep['kind'] == 'dev':
            allowed = allowed | DEV_ALLOWED.get(name, set())
        if target in packages and target not in allowed:
            errors.append(f'{name} -> {target}: violates the dependency policy')
        if (target in BOUNDARIES and name not in BOUNDARIES[target]
                and not (dep['kind'] == 'build'
                         and name in BUILD_BOUNDARIES.get(target, set()))
                # Library file moves require atomic no-overwrite rename.
                and not (name == 'hex-library' and target == 'rustix'
                         and dep['kind'] is None and set(dep.get('features', [])) == {'fs'}
                         and dep.get('target') == 'cfg(any(target_os = "linux", target_os = "macos"))')
                # Report intake config/outbox reads use O_NOFOLLOW and redaction reads OS uname hostname.
                and not (name == 'hex-report' and target == 'rustix'
                         and dep['kind'] is None and set(dep.get('features', [])) == {'fs', 'system'}
                         and dep.get('target') == 'cfg(any(target_os = "linux", target_os = "macos"))')
                # Diagnostic log segment reads use O_NOFOLLOW | O_NONBLOCK to reject symlinks and FIFOs.
                and not (name == 'hex-diagnostics' and target == 'rustix'
                         and dep['kind'] is None and set(dep.get('features', [])) == {'fs'}
                         and dep.get('target') == 'cfg(any(target_os = "linux", target_os = "macos"))')
                # Dense live disk workers may request QoS once after preparation.
                and not (name == 'hex-stream' and target == 'qos-threads'
                         and dep['kind'] is None and dep.get('target')
                         == 'cfg(all(target_os = "macos", target_arch = "aarch64"))')
                # Only safe CPU-clock probes, never a production audio edge.
                and not (dep['kind'] == 'dev' and name == 'hex-audio'
                         and target == 'rustix'
                         and set(dep.get('features', [])) <= {'std', 'time'})):
            errors.append(f'{name}: {target} belongs in its declared platform/UI boundary')
if errors:
    print('\n'.join(errors), file=sys.stderr)
    sys.exit(1)
print(f'architecture policy passed: {len(packages)} crates with explicit purposes and boundaries')
