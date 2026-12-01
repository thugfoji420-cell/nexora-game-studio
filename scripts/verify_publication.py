#!/usr/bin/env python3
"""Verify a Nexora publication from its bytes and its signed attestation.

The scorer reads JSON. `verify_lod0_evidence.py` reads bytes but knows nothing
about *delivery*. This gate closes the last step: it is meant to run immediately
before an artifact directory is published or handed to a player, and it answers
one question — "may these exact bytes be published, and who says so?"

Two modes
---------
    # before publishing: verify, then describe what would be published
    python scripts/verify_publication.py emit \
        --report <dir>/processing_report.json --dir <dir> --out attestation.json

    # at the trust boundary: verify again from scratch, then check the signature
    python scripts/verify_publication.py check \
        --report <dir>/processing_report.json --dir <dir> \
        --attestation attestation.json --trust-store trust.json

What the signature proves
-------------------------
A valid Ed25519 signature proves that the holder of a trusted private key signed
*this* attestation payload. It does not prove the producer ran honestly, that the
machine was uncompromised, or that a human approved publication. Those are
different controls; this gate is the byte-and-identity half of them.

The gate never invents trust: without `--trust-store` there is no signer to check
against, and `check` refuses rather than treating a self-consistent JSON file as
authenticated. Hash equality is not a signature.

Exit codes: 0 PASS, 2 MISSING, 3 INVALID, 4 CONTRADICTED, 5 UNVERIFIABLE.
"""

import argparse
import base64
import hashlib
import json
import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import verify_lod0_evidence as verifier  # noqa: E402

ATTESTATION_SCHEMA = "nexora-publication-attestation/1.0"
SIGNATURE_SCHEMA = "nexora-publication-signature/1.0"
TRUST_SCHEMA = "nexora-trust-store/1.0"
DOMAIN = b"nexora-publication-attestation/1.0\n"
MASTER = verifier.MASTER_ARTIFACT

PASS = "PASS"
MISSING = verifier.MISSING
INVALID = verifier.INVALID
CONTRADICTED = verifier.CONTRADICTED
UNVERIFIABLE = verifier.UNVERIFIABLE
EXIT_CODES = {PASS: 0, MISSING: 2, INVALID: 3, CONTRADICTED: 4, UNVERIFIABLE: 5}

TIERS = ("ARTIFACT_BOUND", "DELIVERED_MASTER")

# The allow-list and output-path rule set, versioned so an attestation says which
# policy it was produced under. Mirrored by `publication_gate::POLICY_VERSION` in
# the Rust delivery path; a change to either must name a new version.
POLICY_VERSION = "nexora-delivery-evidence/1.1"


def _output_refusal(out_path, directory):
    """Refuse an attestation path that would become part of the publication.

    Writing inside the attested directory adds a file the manifest does not
    register, so the next verification describes a different set than the one
    that was signed. The path is resolved first, so a symlinked parent that
    points inside the publication is refused as well; an output that only looks
    outside is still inside. Nothing is written when this returns a refusal.
    """
    root = pathlib.Path(directory)
    if not root.is_dir():
        # build_payload reports the missing directory; there is no root to
        # compare an output path against.
        return None
    try:
        resolved_root = root.resolve()
        candidate = pathlib.Path(out_path)
        resolved_out = (candidate.parent.resolve() / candidate.name).resolve()
    except OSError as exc:
        return (INVALID, "the output path cannot be resolved: %s" % exc)
    if resolved_out == resolved_root:
        return (INVALID, "--out names the publication directory itself")
    if resolved_root in resolved_out.parents:
        return (INVALID, "--out is inside the publication directory %s; the "
                         "attestation would become part of the attested set"
                 % resolved_root)
    return None

# The roles a publication may declare. An unknown role is not "some other file":
# it is a manifest the gate cannot interpret, so it is refused.
KNOWN_ROLES = {"master", "lod1", "lod2", "collider"}
# Geometry is what gets shipped and consumed; a GLB that the manifest does not
# register would ship unverified.
DELIVERABLE_SUFFIXES = {".glb", ".gltf"}
# Producer by-products that may share the directory. Anything else -- an
# executable, a script, a shader that the manifest does not cover -- is refused.
ALLOWED_SUFFIXES = {".glb", ".gltf", ".json", ".png", ".jpg", ".jpeg", ".exr",
                    ".hdr", ".blend", ".log", ".txt", ".bin", ".ktx2", ".md"}


# --------------------------------------------------------------------- crypto
def _ed25519():
    """The Ed25519 implementation, or None when it is not installed.

    `cryptography` is present in this environment but is not declared as a project
    dependency; when it is missing the gate reports UNVERIFIABLE instead of
    pretending a hash is a signature.
    """
    try:
        from cryptography.exceptions import InvalidSignature
        from cryptography.hazmat.primitives.asymmetric.ed25519 import (
            Ed25519PrivateKey, Ed25519PublicKey)
    except ImportError:
        return None
    return {"InvalidSignature": InvalidSignature, "Private": Ed25519PrivateKey,
            "Public": Ed25519PublicKey}


def canonical(payload):
    """One unambiguous byte string per attestation.

    Sorted keys, no insignificant whitespace, UTF-8, a fixed domain prefix. Two
    encoders that disagree produce different signatures, which is a failed
    verification rather than a silent equivalence.
    """
    return DOMAIN + json.dumps(payload, sort_keys=True, separators=(",", ":"),
                               ensure_ascii=False).encode("utf-8")


def _b64(data):
    return base64.b64encode(data).decode("ascii")


def _unb64(text):
    return base64.b64decode(text.encode("ascii"), validate=True)


# ------------------------------------------------------------------- payload
def _sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def _source_revision(directory):
    """The git revision that produced the tree, when this directory is in one."""
    try:
        completed = subprocess.run(["git", "rev-parse", "HEAD"],
                                   cwd=str(pathlib.Path(directory).resolve()),
                                   capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.SubprocessError):
        return None
    if completed.returncode != 0:
        return None
    revision = completed.stdout.strip()
    return revision if verifier._is_sha256(revision) else None


def _artifact_rows(directory, report):
    """Every artifact this publication ships, from the run manifest if it exists.

    The manifest is a producer record, so a disagreement between it and the bytes
    is a contradiction, not a detail: it is the file that lists what ships.
    """
    directory = pathlib.Path(directory)
    rows = []
    manifest_path = directory / "run_manifest.json"
    if manifest_path.is_symlink():
        return None, ("INVALID", "run_manifest.json is a symlink; the manifest must be a "
                                 "real file in the publication")
    if not manifest_path.is_file():
        if manifest_path.exists():
            return None, ("INVALID", "run_manifest.json is not a regular file")
        # Without a manifest only the master would be attested, and the LODs would
        # ship unverified under a "verified publication" verdict.
        return None, ("MISSING", "the publication carries no run_manifest.json, so its "
                                  "shipped set is undefined")
    if True:
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as exc:
            return None, ("INVALID", "run_manifest.json is not readable JSON: %s" % exc)
        entries = manifest.get("artifacts")
        if not isinstance(entries, list) or not entries:
            return None, ("INVALID", "run_manifest.json lists no artifacts")
        identities = {}
        for entry in entries:
            if not isinstance(entry, dict):
                return None, ("INVALID", "a run_manifest artifact entry is not an object")
            name = entry.get("path")
            if not isinstance(name, str) or not name or "/" in name or "\\" in name \
                    or ".." in name:
                return None, ("INVALID", "run_manifest names an unusable path %r" % (name,))
            role = entry.get("role")
            if role not in KNOWN_ROLES:
                return None, ("INVALID", "run_manifest names the unknown role %r for %r"
                              % (role, name))
            path = directory / name
            if path.is_symlink():
                return None, ("INVALID", "%r is a symlink" % name)
            if not path.is_file():
                return None, ("MISSING", "required artifact %r is absent" % name)
            # Two names for one physical file (a hard link, or the same file reached
            # twice) means the manifest describes fewer artifacts than it claims.
            try:
                status = path.stat()
            except OSError as exc:
                return None, ("INVALID", "%r cannot be inspected: %s" % (name, exc))
            identity = (status.st_dev, status.st_ino)
            if identity in identities:
                return None, ("INVALID", "%r and %r are the same physical file"
                              % (identities[identity], name))
            identities[identity] = name
            data = path.read_bytes()
            row = {"role": entry.get("role") or "unknown", "name": name,
                   "sha256": _sha256_bytes(data), "bytes": len(data)}
            recorded_sha = entry.get("sha256")
            recorded_bytes = entry.get("bytes")
            if recorded_sha is not None and recorded_sha != row["sha256"]:
                return None, ("CONTRADICTED", "run_manifest sha256 for %r disagrees with "
                                              "the file" % name)
            if recorded_bytes is not None and recorded_bytes != row["bytes"]:
                return None, ("CONTRADICTED", "run_manifest size for %r disagrees with "
                                              "the file" % name)
            if any(existing["name"].lower() == name.lower() for existing in rows):
                return None, ("INVALID", "run_manifest registers %r twice" % name)
            if any(existing["role"] == role for existing in rows):
                return None, ("INVALID", "two artifacts claim the %r role" % role)
            rows.append(row)

    listed = {row["name"].lower() for row in rows}
    for candidate in sorted(directory.iterdir()):
        if not candidate.is_file():
            continue
        suffix = candidate.suffix.lower()
        if suffix in DELIVERABLE_SUFFIXES and candidate.name.lower() not in listed:
            return None, ("INVALID", "%r ships beside the publication but the manifest "
                                     "does not register it" % candidate.name)
        if suffix not in ALLOWED_SUFFIXES:
            return None, ("INVALID", "%r is not a file type a publication may contain"
                          % candidate.name)
    rows.sort(key=lambda row: row["name"])
    if not any(row["role"] == "master" for row in rows):
        return None, ("CONTRADICTED", "the shipped set contains no master artifact")
    return rows, None


def _attestation_linkage(directory):
    """The producer's own commit marker must still describe this publication.

    `run_attestation.json` is written last and names the manifest digest and run
    id. A stale marker (left over from an earlier run in the same directory)
    otherwise travels with a new publication and claims a commit that did not
    happen.
    """
    path = directory / "run_attestation.json"
    if path.is_symlink():
        return (INVALID, "run_attestation.json is a symlink")
    if not path.exists():
        return None
    if not path.is_file():
        return (INVALID, "run_attestation.json is not a regular file")
    try:
        attestation = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        return (INVALID, "run_attestation.json is not readable JSON: %s" % exc)
    if not isinstance(attestation, dict):
        return (INVALID, "run_attestation.json is not an object")
    manifest_path = directory / "run_manifest.json"
    if not manifest_path.is_file():
        return (INVALID, "run_manifest.json is missing or not a regular file, so the "
                         "attestation cannot be matched to it")
    try:
        manifest_bytes = manifest_path.read_bytes()
    except OSError as exc:
        return (INVALID, "run_manifest.json cannot be read: %s" % exc)
    recorded = (attestation.get("manifest") or {}) if isinstance(
        attestation.get("manifest"), dict) else {}
    if recorded.get("sha256") != _sha256_bytes(manifest_bytes):
        return (CONTRADICTED, "run_attestation.json names a different manifest: the "
                              "publication is either stale or was never committed")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        return (INVALID, "run_manifest.json is not readable JSON: %s" % exc)
    run_id = (manifest.get("run") or {}).get("run_id")
    if attestation.get("run_id") != run_id:
        return (CONTRADICTED, "run_attestation.json and the manifest name different runs")
    return None


def build_payload(report_path, directory, attested_at=None):
    """Verify the publication and describe it, or explain why it cannot be described."""
    report_path = pathlib.Path(report_path)
    directory = pathlib.Path(directory)
    if not report_path.is_file():
        return None, (MISSING, "no report at %s" % report_path)
    if not directory.is_dir():
        return None, (MISSING, "no publication directory at %s" % directory)
    if directory.is_symlink():
        return None, (INVALID, "the publication directory is a symlink; the payload would "
                               "not identify the root that was verified")
    try:
        root = directory.resolve()
        report_resolved = report_path.resolve()
    except OSError as exc:
        return None, (INVALID, "the publication paths cannot be resolved: %s" % exc)
    if report_resolved.parent != root:
        return None, (CONTRADICTED, "the report is not inside the publication directory")
    if report_path.is_symlink():
        return None, (INVALID, "the report is a symlink")
    refusal = _attestation_linkage(directory)
    if refusal:
        return None, refusal
    try:
        report_bytes = report_path.read_bytes()
        report = json.loads(report_bytes.decode("utf-8"))
    except (OSError, ValueError, UnicodeDecodeError) as exc:
        return None, (INVALID, "the report is unreadable JSON: %s" % exc)

    outcome = verifier.verify(report_path, directory)
    rows, refusal = _artifact_rows(directory, report)
    if refusal:
        return None, refusal
    if outcome["result"] != verifier.VERIFIED:
        return None, (outcome["result"],
                      "the artifact verifier refused the publication: %s"
                      % outcome["reason"])
    if outcome["tier"] not in TIERS:
        return None, (CONTRADICTED, "the evidence tier %r is not publishable"
                      % (outcome["tier"],))

    master = next(row for row in rows if row["role"] == "master")
    if master["name"] != MASTER or outcome["artifact"]["sha256"] != master["sha256"]:
        return None, (CONTRADICTED, "the shipped master is not the artifact the LOD0 "
                                    "evidence verified")

    producer = report.get("pipeline") or {}
    schema = report.get("schema") or {}
    payload = {
        "schema": ATTESTATION_SCHEMA,
        "attested_at": attested_at,
        "publication": {
            "policy_version": POLICY_VERSION,
            "report": {"name": report_path.name,
                       "sha256": _sha256_bytes(report_bytes),
                       "bytes": len(report_bytes)},
            # The manifest is the producer's own record of what ships. Binding it
            # means an edit to the document itself -- not just to the files it
            # lists -- is a contradiction against a signed attestation.
            "manifest": {"name": "run_manifest.json",
                         "sha256": _sha256_bytes(
                             (pathlib.Path(directory) / "run_manifest.json").read_bytes()),
                         "bytes": (pathlib.Path(directory)
                                   / "run_manifest.json").stat().st_size},
            "artifacts": rows,
            "evidence_tier": outcome["tier"],
            "verdict": outcome["result"],
            "lod0_triangles": outcome["computed"]["finite_triangles"],
            "lod0_artifact": outcome["artifact"]["name"],
        },
        "producer": {
            "processor": producer.get("processor"),
            "report_schema": schema.get("producer_report"),
            "evidence_contract": schema.get("report_evidence"),
            "run_id": (report.get("run") or {}).get("run_id"),
            "source_revision": _source_revision(directory),
        },
        "verifier": {
            "policy": outcome["policy"],
            "reader": (outcome["computed"] or {}).get("reader"),
            "file_sha256": _sha256_bytes(pathlib.Path(__file__).read_bytes()),
        },
    }
    return payload, None


# -------------------------------------------------------------------- signing
def sign(payload, key_path):
    crypto = _ed25519()
    if crypto is None:
        return None, (UNVERIFIABLE, "the `cryptography` package is not installed, so no "
                                    "signature can be produced")
    try:
        from cryptography.hazmat.primitives import serialization
        key = serialization.load_pem_private_key(pathlib.Path(key_path).read_bytes(),
                                                 password=None)
    except (OSError, ValueError, TypeError) as exc:
        return None, (INVALID, "the signing key at %s could not be loaded: %s"
                      % (key_path, exc))
    if not isinstance(key, crypto["Private"]):
        return None, (INVALID, "the signing key is not an Ed25519 private key")
    signature = key.sign(canonical(payload))
    return {"schema": SIGNATURE_SCHEMA, "algorithm": "ed25519",
            "key_id": key_path_name(key_path), "signature": _b64(signature),
            "payload_sha256": _sha256_bytes(canonical(payload))}, None


def key_path_name(key_path):
    """The signer id a key file declares, or its file name.

    A key id is declared by the signer; the trust store must list the same id, so
    a key cannot name itself into trust.
    """
    path = pathlib.Path(key_path)
    sidecar = path.with_suffix(path.suffix + ".id")
    if sidecar.is_file():
        text = sidecar.read_text(encoding="utf-8").strip()
        if text:
            return text
    return path.stem


def check_signature(payload, attestation, trust_store_path, key_id=None):
    crypto = _ed25519()
    if crypto is None:
        return None, (UNVERIFIABLE, "the `cryptography` package is not installed")
    if not trust_store_path:
        return None, (UNVERIFIABLE, "no trust store supplied: a self-consistent JSON file "
                                    "is not an authenticated attestation")
    store_path = pathlib.Path(trust_store_path)
    if not store_path.is_file():
        return None, (UNVERIFIABLE, "the trust store %s does not exist" % store_path)
    try:
        store = json.loads(store_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        return None, (INVALID, "the trust store is not readable JSON: %s" % exc)
    if store.get("schema") != TRUST_SCHEMA:
        return None, (INVALID, "the trust store schema is %r, not %r"
                      % (store.get("schema"), TRUST_SCHEMA))
    signers = store.get("signers")
    if not isinstance(signers, dict) or not signers:
        return None, (UNVERIFIABLE, "the trust store lists no signers")
    identity = key_id or attestation.get("key_id")
    if not isinstance(identity, str) or not identity:
        return None, (INVALID, "the attestation does not name a signer")
    signer = signers.get(identity)
    if not isinstance(signer, dict):
        return None, (UNVERIFIABLE, "the signer %r is not in the trust store" % identity)
    if signer.get("revoked") is not False:
        return None, (UNVERIFIABLE, "the signer %r is revoked or its revocation state is "
                                    "unstated" % identity)
    if signer.get("algorithm") != "ed25519":
        return None, (UNVERIFIABLE, "the signer %r uses %r, which this gate does not "
                                    "implement" % (identity, signer.get("algorithm")))
    try:
        public_bytes = _unb64(signer["public_key_b64"])
        signature = _unb64(attestation["signature"])
    except (KeyError, TypeError, ValueError) as exc:
        return None, (INVALID, "the signer's public key or the signature is malformed: %s"
                      % exc)
    # Ed25519 has fixed lengths. Checking them here is what separates "malformed"
    # from "wrong": a truncated signature is not a signature that happens to fail.
    if len(public_bytes) != 32:
        return None, (INVALID, "the trusted public key is %d bytes, not 32"
                      % len(public_bytes))
    if len(signature) != 64:
        return None, (INVALID, "the signature is %d bytes, not 64" % len(signature))
    try:
        public = crypto["Public"].from_public_bytes(public_bytes)
    except ValueError as exc:
        return None, (INVALID, "the trusted public key is malformed: %s" % exc)
    try:
        public.verify(signature, canonical(payload))
    except crypto["InvalidSignature"]:
        return None, (CONTRADICTED, "the signature does not match this attestation")
    except ValueError as exc:
        return None, (INVALID, "the signature is not a valid Ed25519 signature: %s" % exc)
    return identity, None


# ----------------------------------------------------------------------- gate
def emit(args):
    # Refused before anything is read or written: an attestation cannot be part
    # of the set it attests.
    refusal = _output_refusal(args.out, args.dir)
    if refusal:
        return _report(None, None, refusal)
    payload, refusal = build_payload(args.report, args.dir,
                                     attested_at=args.attested_at or _now())
    if refusal:
        return _report(payload, None, refusal)
    attestation = {"schema": ATTESTATION_SCHEMA, "payload": payload, "signature": None}
    if args.sign_key:
        signature, refusal = sign(payload, args.sign_key)
        if refusal:
            return _report(payload, None, refusal)
        attestation["signature"] = signature
    pathlib.Path(args.out).write_text(json.dumps(attestation, indent=1, sort_keys=True),
                                      encoding="utf-8")
    print("attestation written to %s%s" % (args.out, "" if args.sign_key else " (unsigned)"))
    return 0


def _now():
    import datetime
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def check(args):
    attestation_path = pathlib.Path(args.attestation)
    if not attestation_path.is_file():
        return _report(None, None, (MISSING, "no attestation at %s" % attestation_path))
    try:
        attestation = json.loads(attestation_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        return _report(None, None, (INVALID, "the attestation is unreadable JSON: %s" % exc))
    if attestation.get("schema") != ATTESTATION_SCHEMA:
        return _report(None, None, (INVALID, "the attestation schema is %r"
                                    % (attestation.get("schema"),)))
    signed = attestation.get("payload")
    if not isinstance(signed, dict):
        return _report(None, None, (INVALID, "the attestation has no payload object"))

    # The current state is re-derived, not trusted: a valid signature over a stale
    # payload must not describe the files on disk now.
    payload, refusal = build_payload(args.report, args.dir,
                                     attested_at=signed.get("attested_at"))
    if refusal:
        return _report(None, signed, refusal)
    if canonical(payload) != canonical(signed):
        differing = sorted(set(json.dumps(payload, sort_keys=True)) ^
                           set(json.dumps(signed, sort_keys=True)))
        return _report(payload, signed,
                       (CONTRADICTED, "the signed attestation does not describe this "
                                      "publication (%d differing characters in the "
                                      "canonical form)" % len(differing)))
    if args.require_tier:
        tier = (payload.get("publication") or {}).get("evidence_tier")
        if tier != args.require_tier:
            return _report(payload, signed,
                           (CONTRADICTED, "the evidence tier is %r, and %r is required"
                            % (tier, args.require_tier)))
    signature = attestation.get("signature")
    if not isinstance(signature, dict):
        return _report(payload, signed,
                       (UNVERIFIABLE, "the attestation is unsigned; a hash is not a "
                                      "signature"))
    if signature.get("schema") != SIGNATURE_SCHEMA:
        return _report(payload, signed, (INVALID, "the signature block schema is %r"
                                         % (signature.get("schema"),)))
    if signature.get("payload_sha256") != _sha256_bytes(canonical(payload)):
        return _report(payload, signed,
                       (CONTRADICTED, "the signature was made over a different payload"))
    identity, refusal = check_signature(payload, signature, args.trust_store,
                                       key_id=signature.get("key_id"))
    if refusal:
        return _report(payload, signed, refusal)
    return _report(payload, signed, None, signer=identity)


def _report(payload, signed, refusal, signer=None):
    result = PASS if refusal is None else refusal[0]
    outcome = {"schema": "nexora-publication-verification/1.0", "result": result,
               "reason": "the publication verifies from its bytes and its attestation is "
                         "signed by %s" % signer if refusal is None else refusal[1],
               "signer": signer,
               "publication": (payload or {}).get("publication"),
               "attested_at": (payload or {}).get("attested_at")}
    print(json.dumps(outcome, indent=1, sort_keys=True))
    return EXIT_CODES[result]


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Verify a publication's bytes and its signed attestation.")
    sub = parser.add_subparsers(dest="mode", required=True)
    for name in ("emit", "check"):
        part = sub.add_parser(name)
        part.add_argument("--report", required=True)
        part.add_argument("--dir", required=True, help="publication directory")
        if name == "emit":
            part.add_argument("--out", required=True, help="attestation output path")
            part.add_argument("--sign-key", help="PEM Ed25519 private key (external, "
                                                 "never in the repository)")
            part.add_argument("--attested-at")
        else:
            part.add_argument("--attestation", required=True)
            part.add_argument("--trust-store", help="trusted signer public keys")
            part.add_argument("--require-tier", choices=list(TIERS))
    args = parser.parse_args(argv)
    return emit(args) if args.mode == "emit" else check(args)


if __name__ == "__main__":
    # An internal error is not a verdict. Fail closed as UNVERIFIABLE with a stated
    # reason rather than letting a traceback exit as an undefined status.
    try:
        sys.exit(main())
    except SystemExit:
        raise
    except Exception as exc:  # noqa: BLE001 - the gate must never exit undefined
        print(json.dumps({"schema": "nexora-publication-verification/1.0",
                          "result": UNVERIFIABLE,
                          "reason": "the gate could not complete: %s: %s"
                                    % (type(exc).__name__, exc)}, indent=1))
        sys.exit(EXIT_CODES[UNVERIFIABLE])
