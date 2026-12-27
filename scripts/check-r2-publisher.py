#!/usr/bin/env python3
"""Refuse a boto3 that cannot send the If-None-Match guard of immutable release objects.

The release workflows run this with the interpreter that later publishes, before the long
build. Presigning validates the parameters against the installed service model and sends
nothing, so it needs neither the network nor the real credentials.
"""
import importlib.util
import os
from pathlib import Path


def main():
    source = Path(__file__).with_name("linux-appimage.py")
    spec = importlib.util.spec_from_file_location("ok_player_release", source)
    release = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(release)
    os.environ.update(R2_ENDPOINT=f"https://{'0' * 32}.r2.cloudflarestorage.com",
                      R2_ACCESS_KEY_ID="check", R2_SECRET_ACCESS_KEY="check")
    try:
        import boto3

        release.Store().client.generate_presigned_url("put_object", Params={
            "Bucket": release.BUCKET, "Key": "check", "IfNoneMatch": "*"})
    except Exception as error:
        raise SystemExit(f"This boto3 cannot publish immutable release objects: {error}") from None
    print(f"boto3 {boto3.__version__} accepts IfNoneMatch on put_object")


if __name__ == "__main__":
    main()
