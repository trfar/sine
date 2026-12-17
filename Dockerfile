# ---- build stage ----
# rust:alpine is musl-based, so `cargo build` produces a statically linked
# binary that runs in the scratch runtime below (no glibc dependency).
FROM rust:1-alpine AS build
# ring (rustls' crypto backend) compiles C/asm; make sure a C toolchain is present.
RUN apk add --no-cache build-base
WORKDIR /app
COPY . .
RUN cargo build --release --bin sine

# ---- runtime stage ----
# Self-contained: the binary links rustls with bundled webpki-roots, so it needs
# no CA certs, no OpenSSL, and no shell — just the binary and the web assets.
FROM scratch
COPY --from=build /app/static /app/static
COPY --from=build /app/target/release/sine /sine
ENV SINE_STATIC=/app/static
EXPOSE 8080
# Exec-form HEALTHCHECK (scratch has no shell): the binary TCP-probes its own port.
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD ["/sine", "healthcheck"]
# Run unprivileged: the app writes nothing to disk and binds port 8080 (>1024).
USER 65534
ENTRYPOINT ["/sine"]
CMD ["serve", "--host", "0.0.0.0", "--port", "8080"]