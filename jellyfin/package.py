"""Build a Jellyfin catalog manifest and ZIP from the release build outputs."""

import argparse
import hashlib
import json
import re
from datetime import datetime, timezone
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repository", help="GitHub repository (owner/name)")
    parser.add_argument("version", help="Version the plugin assembly was built with (x.y.z)")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", args.version):
        parser.error("version must have the form x.y.z")

    root = Path(__file__).resolve().parents[1]
    args.output.mkdir(parents=True, exist_ok=True)
    archive_path = args.output / f"homeassistant-lights-jellyfin-{args.version}.zip"
    payload = {
        "HueSync.Jellyfin.dll": root / "jellyfin/bin/Release/net10.0/HueSync.Jellyfin.dll",
        "hue-scene-analyzer-linux-x64": root / "target/x86_64-unknown-linux-musl/release/hue-scene-analyzer",
        "hue-scene-analyzer-linux-arm64": root / "target/aarch64-unknown-linux-musl/release/hue-scene-analyzer",
        "LICENSE": root / "LICENSE",
    }
    with ZipFile(archive_path, "w", compression=ZIP_DEFLATED) as archive:
        for name, path in payload.items():
            entry = ZipInfo(name)
            entry.create_system = 3  # Unix file modes
            entry.external_attr = (0o100755 if name.startswith("hue-scene-analyzer-") else 0o100644) << 16
            archive.writestr(entry, path.read_bytes(), compress_type=ZIP_DEFLATED)

    with archive_path.open("rb") as archive:
        # Jellyfin's plugin installer requires an MD5 checksum of the ZIP.
        checksum = hashlib.file_digest(archive, "md5").hexdigest()

    manifest = [{
        "guid": "40328a87-83cf-41e6-bb91-d06352734703",
        "name": "HomeAssistant Lights",
        "description": "Analyze local Jellyfin videos and sync Home Assistant lights to scene colors.",
        "overview": "Scene-synced Home Assistant lighting",
        "owner": args.repository.split("/", 1)[0],
        "category": "General",
        "versions": [{
            "version": f"{args.version}.0",
            "targetAbi": "12.4.0.0",
            "sourceUrl": f"https://github.com/{args.repository}/releases/download/jellyfin-v{args.version}/{archive_path.name}",
            "checksum": checksum,
            "timestamp": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        }],
    }]
    (args.output / "homeassistant-lights-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
