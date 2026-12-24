# The Home Assistant add-on: the released static usbip-server in Home
# Assistant's base image. Home Assistant builds it with only this folder as
# context, so it cannot compile the server.
ARG BUILD_FROM=ghcr.io/home-assistant/amd64-base:latest
FROM $BUILD_FROM

ARG BUILD_ARCH=amd64
# "latest", or a tag such as v0.6.0. Releases up to v0.5.1 do not have the files.
ARG ANYPLUG_RELEASE=latest
ARG RELEASES_URL=https://github.com/stanvx/AnyPlug/releases

RUN apk add --no-cache curl jq
RUN set -eu; \
    case "${BUILD_ARCH}" in \
        amd64) file=usbip-server-x86_64-linux.tar.gz ;; \
        aarch64) file=usbip-server-aarch64-linux.tar.gz ;; \
        *) echo "There is no build for ${BUILD_ARCH}" >&2; exit 1 ;; \
    esac; \
    if [ "${ANYPLUG_RELEASE}" = latest ]; then url="${RELEASES_URL}/latest/download"; \
    else url="${RELEASES_URL}/download/${ANYPLUG_RELEASE}"; fi; \
    mkdir /tmp/anyplug; cd /tmp/anyplug; \
    curl -fsSL -O "${url}/${file}" -O "${url}/SHA256SUMS"; \
    grep " ${file}\$" SHA256SUMS | sha256sum -c -; \
    tar -xzf "${file}" usbip-server 2>/dev/null || tar -xzf "${file}" ./usbip-server; \
    install -m 755 usbip-server /usr/local/bin/usbip-server; \
    cd /; rm -r /tmp/anyplug; \
    usbip-server --help > /dev/null

COPY run.sh /run.sh
CMD ["/bin/sh", "/run.sh"]
