# usbip-server as a static binary in a small image.
#
# The Alpine Rust toolchain links statically, but Alpine has no static libusb,
# so do NOT install libusb-dev here: pkg-config would find it and the link step
# would fail on the missing libusb-1.0.a. Without it, libusb1-sys compiles the
# libusb it bundles, which needs linux-headers.

FROM rust:1.97-alpine AS builder
RUN apk add --no-cache musl-dev linux-headers
WORKDIR /app
COPY . .
RUN cargo build --release --locked -p usbip-server --bin usbip-server

FROM alpine:3.22
COPY --from=builder /app/target/release/usbip-server /usr/local/bin/usbip-server
# Fail the build, not the deployment, if the binary cannot start here.
RUN usbip-server --help > /dev/null
# The identity key, the paired clients and the API token. Keep it in a volume,
# or every new container has to be paired again.
ENV ANYPLUG_STATE_DIR=/var/lib/anyplug
VOLUME /var/lib/anyplug
EXPOSE 3240/tcp
ENTRYPOINT ["usbip-server"]
# Only paired clients are served: docker exec CONTAINER usbip-server pair
CMD ["--bind", "0.0.0.0", "--port", "3240"]
