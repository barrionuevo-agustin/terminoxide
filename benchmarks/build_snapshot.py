#!/usr/bin/env python3
"""Rebuild a combined terminology snapshot from checksummed local releases."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile


SYSTEMS = ("snomed-ct", "loinc", "icd-10", "icd-11")


def sha256(path):
    with path.open("rb") as stream:
        digest = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def stage_input(entry, role, parent, staging):
    path = (parent / entry["file"]).resolve(strict=True)
    expected = entry["sha256"]
    if not isinstance(expected, str) or re.fullmatch(r"[a-fA-F0-9]{64}", expected) is None:
        raise ValueError(f"{role}: expected a SHA-256 digest")
    if not path.is_file():
        raise ValueError(f"{role}: expected a regular file")
    directory = staging / role
    directory.mkdir()
    copied = directory / path.name
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as source, copied.open("xb") as destination:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            destination.write(chunk)
            digest.update(chunk)
            size += len(chunk)
    actual = digest.hexdigest()
    if actual != expected.lower():
        raise ValueError(f"{role}: SHA-256 mismatch for {path.name}: expected {expected}, found {actual}")
    return copied, {"role": role, "file_name": path.name, "sha256": actual, "bytes": size}


def stage_recipe(recipe, parent, staging):
    releases = recipe["releases"]
    if set(releases) != set(SYSTEMS):
        raise ValueError("specify one release for each of snomed-ct, loinc, icd-10, and icd-11")
    paths = {}
    evidence = []
    for system in SYSTEMS:
        expected_version = releases[system]["version"]
        if not isinstance(expected_version, str) or not expected_version.strip():
            raise ValueError(f"{system}: expected a pinned release version")
        paths[system], proof = stage_input(releases[system], system, parent, staging)
        evidence.append({**proof, "version": expected_version})

    flags = []
    if recipe.get("scopes") is not None:
        scope, proof = stage_input(recipe["scopes"], "scopes", parent, staging)
        flags.extend(("--scopes", scope))
        evidence.append(proof)
    for field, flag in (("value_sets", "--value-set"), ("concept_maps", "--concept-map")):
        for position, entry in enumerate(recipe.get(field, []), 1):
            artifact, proof = stage_input(entry, f"{field}-{position}", parent, staging)
            flags.extend((flag, artifact))
            evidence.append(proof)
    return paths, flags, evidence


def require_absent(path):
    if path.exists() or path.is_symlink():
        raise FileExistsError(f"snapshot destination already exists: {path}")


def verify_manifest(path, releases):
    with path.open(encoding="utf-8") as stream:
        manifest = json.load(stream)
    expected = {
        system: (entry["version"], Path(entry["file"]).name)
        for system, entry in releases.items()
    }
    indexed = {
        entry["system"]: (entry["release_version"], entry["file_name"])
        for entry in manifest["sources"]
    }
    if indexed != expected:
        raise ValueError(f"indexed release identity differs from recipe: {indexed}")
    if manifest["snomed_semantic_version"] != expected["snomed-ct"][0]:
        raise ValueError("the semantic tables and the SNOMED CT terms use different releases")
    return manifest


def build_snapshot(recipe_file, binary, output):
    recipe_file = recipe_file.resolve(strict=True)
    binary = binary.resolve(strict=True)
    builder_digest = sha256(binary)
    output = output.absolute()
    require_absent(output)
    with recipe_file.open(encoding="utf-8-sig") as stream:
        recipe = json.load(stream)

    def run(*args):
        subprocess.run([binary, *args], check=True)

    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".terminoxide-recipe-", dir=output.parent) as temp:
        staging = Path(temp)
        paths, flags, evidence = stage_recipe(recipe, recipe_file.parent, staging)
        terms = staging / "terms"
        requested_snomed = recipe["releases"]["snomed-ct"]["version"]
        run("build", "--source", "snomed-ct", "--input", paths["snomed-ct"],
            "--expect-snomed-version", requested_snomed, "--loinc-input", paths["loinc"],
            "--index", terms)
        for system in ("icd-10", "icd-11"):
            combined = staging / f"terms-{system}"
            run("build", "--source", system, "--input", paths[system],
                "--base-index", terms, "--index", combined)
            terms = combined
        snapshot = staging / "candidate"
        run("reindex", "--from-index", terms, "--snomed-input", paths["snomed-ct"],
            "--index", snapshot, *flags)
        manifest_file = snapshot / "manifest.json"
        manifest = verify_manifest(manifest_file, recipe["releases"])
        builder_version = subprocess.check_output([binary, "--version"], text=True).strip()
        if sha256(binary) != builder_digest:
            raise ValueError("the Terminoxide executable changed during the build")
        provenance = {
            "manifest_sha256": sha256(manifest_file),
            "format_version": manifest["format_version"],
            "builder_version": builder_version,
            "builder_sha256": builder_digest,
            "inputs": evidence,
        }
        with (snapshot / "provenance.json").open("x", encoding="utf-8", newline="\n") as stream:
            json.dump(provenance, stream, indent=2)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        require_absent(output)
        snapshot.rename(output)
    print(f"Published {manifest['concept_count']} concepts to {output}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--recipe", required=True, type=Path, help="Local JSON recipe with pinned inputs.")
    parser.add_argument("--terminoxide", required=True, type=Path, help="Built Terminoxide executable.")
    parser.add_argument("--output", required=True, type=Path, help="New snapshot directory.")
    args = parser.parse_args()
    try:
        build_snapshot(args.recipe, args.terminoxide, args.output)
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"error: {error}\n")


if __name__ == "__main__":
    main()
