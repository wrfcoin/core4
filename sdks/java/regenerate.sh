#!/usr/bin/env bash
# Rebuild sdks/generated/java from the node API description. Needs Docker.
# Never edit the generated folder by hand; CI runs this script and fails on a difference.
set -euo pipefail
cd "$(dirname "$0")/../.."
IMAGE='openapitools/openapi-generator-cli:v7.14.0@sha256:a620610d9fabf7ce05310c648417ba168125aac2f4517580030e115921ac1a52'
OUT=sdks/generated/java
# The generator does not delete files it no longer writes.
find "$OUT" -mindepth 1 -maxdepth 1 ! -name .openapi-generator-ignore -exec rm -rf {} +
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/repo" -w /repo "$IMAGE" generate \
  -i docs/api/launch-api.openapi.yaml -c sdks/java/generator.yaml -o "$OUT"
