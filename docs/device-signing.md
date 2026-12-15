# Signing a native device

The local builder accepts an Ed25519 PEM private key. Use OpenSSL 3 or
later (set `--openssl` to its path if the system uses LibreSSL). Keep the
key private and outside the package. For example, from the repository root
with a new private directory and a fresh key filename, run

```sh
openssl genpkey -algorithm ED25519 -out "$HOME/device-publisher.pem"
python3 scripts/build_device_package.py \
  --source third_party/hex-device-abi-qual/fixtures/utility_v1.c \
  --publisher-id example.audio --type-id hex.pkg.utility --display-name utility \
  --device-kind 1 --capabilities 53 --signing-key "$HOME/device-publisher.pem" \
  --out-archive utility.hexdevice --out-receipt utility.receipt.json
```

The example uses the fixture's descriptor. For a new device, give the source
and manifest the same unique type ID. Distribute the archive. Communicate the
publisher ID and public key independently so a host can pin the pair using
`AdmissionPolicy::allow_distribution_key`. The receipt records the public key.
Never automatically trust a key read from a downloaded package. A signature
authenticates the publisher and content. Native code still runs with host
privileges. This does not replace platform signing or quarantine checks.

For ABI v1, `publisher_key_id` is the lowercase hex raw 32-byte Ed25519 public
key. Sign the ASCII prefix `HEXDEV01/Ed25519/v1` followed by one zero byte and
the complete typed manifest as compact UTF-8 JSON with recursively sorted
keys, literal non-ASCII characters, explicit nulls and an empty
`provenance.signature_hex`. Store the 64-byte signature as lowercase hex there.
The signed digest table binds each extracted file to its path and SHA-256.
Without a key the builder emits only a development fixture, which requires
separate explicit test authorization.
