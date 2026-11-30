#!/usr/bin/env bash
# Downloads the model the boot image's inference test uses into
# disk/models, where the data disk is made from: SmolLM2-135M-Instruct,
# quantised to 8 bits (about 145 MB), and its tokenizer. Both are pinned
# to a revision and checked against a SHA-256.
#
# The data disk is made from disk/ only when it does not exist yet; after
# fetching, delete target/disk-x86.img to have the model on it.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
models="$root/disk/models"
mkdir -p "$models"

fetch() {
    local url=$1 file=$2 sha=$3
    if [ -f "$models/$file" ] && echo "$sha  $models/$file" | sha256sum --quiet -c -; then
        return
    fi
    echo "fetching $file"
    curl -sSfL -o "$models/$file.partial" "$url"
    echo "$sha  $models/$file.partial" | sha256sum --quiet -c -
    mv "$models/$file.partial" "$models/$file"
}

fetch https://huggingface.co/bartowski/SmolLM2-135M-Instruct-GGUF/resolve/09816acd5d99df7be770d85ea30822623dab342c/SmolLM2-135M-Instruct-Q8_0.gguf \
    smollm2-135m-instruct-q8_0.gguf \
    5a1395716f7913741cc51d98581b9b1228d80987a9f7d3664106742eb06bba83
fetch https://huggingface.co/HuggingFaceTB/SmolLM2-135M-Instruct/resolve/12fd25f77366fa6b3b4b768ec3050bf629380bac/tokenizer.json \
    smollm2-135m-instruct-tokenizer.json \
    9ca9acddb6525a194ec8ac7a87f24fbba7232a9a15ffa1af0c1224fcd888e47c
