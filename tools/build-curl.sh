#!/usr/bin/env bash
# Builds curl for Jarvis, with OpenSSL for HTTPS, into
# target/ports/curl/out: the curl program and cert.pem, Mozilla's CA
# certificates (from curl's site), which init installs as
# /share/ssl/cert.pem, where this curl and OpenSSL look for them.
#
# Both are fetched at pinned releases, checked against their SHA-256, and
# built unchanged with tools/jarvis-cc.sh. OpenSSL is built without its
# assembly for now (slower crypto): its scripts do not yet recognise the
# assembler through the wrapper.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$root/target/ports/curl"
out="$work/out"
cc="$root/tools/jarvis-cc.sh"

curl_version=8.23.0
curl_sha256=8dadd7d2536a314f982ad05a651b713f426bf7d02cc2c76cffb9796f2218e6c5
openssl_version=3.6.5
openssl_sha256=a2157c2830efdec3788939b00c9b0638306d3f0bbb76dc4832ee503bb397df98
ca_date=2026-11-05
ca_sha256=427c064216761a1e72a8b30f0d954d08cb6e4435a82091fb865afd20c8497285

# Nothing to do if what was built is newer than the C library and this
# script.
if [ -f "$out/curl" ] && [ -f "$out/cert.pem" ] && [ -z "$(find "$root/target/sysroot/lib/libc.a" \
        "$root/tools/jarvis-cc.sh" "$0" -newer "$out/curl" -print -quit)" ]; then
    exit 0
fi
echo "build-curl: building curl $curl_version with OpenSSL $openssl_version" >&2
mkdir -p "$work/downloads" "$out"

# Fetches a URL into downloads unless there, and checks its SHA-256.
fetch() {
    local url=$1 sha256=$2 file="$work/downloads/${1##*/}"
    if [ ! -f "$file" ]; then
        curl -sSfL -o "$file.part" "$url"
        mv "$file.part" "$file"
    fi
    if ! echo "$sha256  $file" | sha256sum --check --quiet; then
        echo "build-curl: $file does not have the expected SHA-256" >&2
        rm -f "$file"
        exit 1
    fi
    echo "$file"
}

openssl_tar=$(fetch "https://github.com/openssl/openssl/releases/download/openssl-$openssl_version/openssl-$openssl_version.tar.gz" "$openssl_sha256")
curl_tar=$(fetch "https://curl.se/download/curl-$curl_version.tar.xz" "$curl_sha256")
ca=$(fetch "https://curl.se/ca/cacert-$ca_date.pem" "$ca_sha256")

# Fresh sources and build directories each time: nothing stale survives
# a new C library.
rm -rf "$work/openssl-$openssl_version" "$work/curl-$curl_version" "$work/build" "$work/openssl"
tar -C "$work" -xzf "$openssl_tar"
tar -C "$work" -xJf "$curl_tar"
mkdir -p "$work/build/openssl" "$work/build/curl"

(cd "$work/build/openssl" && CC="$cc" AR=ar RANLIB=ranlib perl "$work/openssl-$openssl_version/Configure" \
    linux-x86_64 no-asm no-shared no-dso no-engine no-afalgeng no-tests no-docs no-async no-module \
    --prefix="$work/openssl" --openssldir=/share/ssl >configure.log 2>&1 &&
    make -j"$(nproc)" build_libs >make.log 2>&1 && make install_dev >install.log 2>&1) || {
    echo "build-curl: OpenSSL failed; see $work/build/openssl/*.log" >&2
    exit 1
}

(cd "$work/build/curl" && CC="$cc" AR=ar RANLIB=ranlib "$work/curl-$curl_version/configure" \
    --host=x86_64-unknown-redox --with-openssl="$work/openssl" \
    --with-ca-bundle=/share/ssl/cert.pem --without-ca-path \
    --without-libpsl --without-zlib --without-brotli --without-zstd --without-nghttp2 \
    --without-libidn2 --without-librtmp --without-libssh2 --disable-ldap \
    --disable-shared --enable-static --disable-docs --disable-manual >configure.log 2>&1 &&
    make -j"$(nproc)" >make.log 2>&1) || {
    echo "build-curl: curl failed; see $work/build/curl/*.log" >&2
    exit 1
}

strip -o "$out/curl" "$work/build/curl/src/curl"
cp "$ca" "$out/cert.pem"
echo "build-curl: curl for Jarvis in $out" >&2
