"""Sign a publication's payload with a disposable test key (R-4r fixture).

    python scripts/r4r_sign_fixture.py <publication-dir> <work-dir>

Writes into <work-dir>:
  * `signing_key.pem`  — disposable Ed25519 private key, generated here;
  * `attestation.json` — the signed attestation the Python gate emits;
  * `trust-store.json` — a store naming the key as `r4r-test-key`.

and prints a one-line JSON summary for the caller. Nothing is written into the
publication directory, and the key never leaves the disposable work directory.

This script exists so the Rust verifier can be tested against bytes signed by the
Python implementation rather than against a Rust-made signature.
"""

import json
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import verify_publication as gate  # noqa: E402

KEY_ID = "r4r-test-key"


def main(argv):
    if len(argv) != 3:
        print("usage: r4r_sign_fixture.py <publication-dir> <work-dir>", file=sys.stderr)
        return 2
    publication = pathlib.Path(argv[1])
    work = pathlib.Path(argv[2])
    work.mkdir(parents=True, exist_ok=True)

    payload, refusal = gate.build_payload(publication / "processing_report.json",
                                         publication, attested_at="2026-11-30T00:00:00Z")
    if refusal:
        print(json.dumps({"error": "%s: %s" % refusal}))
        return 3

    crypto = gate._ed25519()
    if crypto is None:
        print(json.dumps({"error": "cryptography is not installed"}))
        return 4
    from cryptography.hazmat.primitives import serialization

    private = crypto["Private"].generate()
    key_path = work / "signing_key.pem"
    key_path.write_bytes(private.private_bytes(
        encoding=serialization.Encoding.PEM,
        format=serialization.PrivateFormat.PKCS8,
        encryption_algorithm=serialization.NoEncryption()))
    public_b64 = gate._b64(private.public_key().public_bytes(
        encoding=serialization.Encoding.Raw,
        format=serialization.PublicFormat.Raw))

    signature, refusal = gate.sign(payload, key_path)
    if refusal:
        print(json.dumps({"error": "%s: %s" % refusal}))
        return 5
    # The gate names a signer by its key file; the fixture names it explicitly so
    # the trust store and the signature agree.
    signature["key_id"] = KEY_ID

    attestation = {"schema": gate.ATTESTATION_SCHEMA, "payload": payload,
                   "signature": signature}
    attestation_path = work / "attestation.json"
    attestation_path.write_text(json.dumps(attestation, indent=1, sort_keys=True),
                                encoding="utf-8")

    store = {"schema": gate.TRUST_SCHEMA,
             "signers": {KEY_ID: {"algorithm": "ed25519",
                                  "public_key_b64": public_b64,
                                  "revoked": False}}}
    store_path = work / "trust-store.json"
    store_path.write_text(json.dumps(store, indent=1, sort_keys=True), encoding="utf-8")

    # A second, genuinely valid key published under the *same* signer id: the
    # public-key substitution attack.
    other = crypto["Private"].generate()
    other_b64 = gate._b64(other.public_key().public_bytes(
        encoding=serialization.Encoding.Raw,
        format=serialization.PublicFormat.Raw))
    other_store = {"schema": gate.TRUST_SCHEMA,
                   "signers": {KEY_ID: {"algorithm": "ed25519",
                                        "public_key_b64": other_b64,
                                        "revoked": False}}}
    other_path = work / "substituted-store.json"
    other_path.write_text(json.dumps(other_store, indent=1, sort_keys=True), encoding="utf-8")

    print(json.dumps({"key_id": KEY_ID, "attestation": str(attestation_path),
                      "trust_store": str(store_path),
                      "substituted_store": str(other_path),
                      "payload_sha256": signature["payload_sha256"]}))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
