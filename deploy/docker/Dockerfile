# Built by .github/workflows/release.yml from the published release binaries (no RUN: no emulation needed).
FROM debian:bookworm-slim
ARG TARGETARCH
COPY ${TARGETARCH}/4alldbd ${TARGETARCH}/4alldb /usr/local/bin/
COPY --chown=65532:65532 data /data
USER 65532:65532
VOLUME /data
EXPOSE 16180
# Loopback bind keeps the default security (TLS is required for remote binds, FR-57):
# use `docker exec -it <container> 4alldb --user admin`, or mount a certificate and pass --bind 0.0.0.0 --tls-cert --tls-key.
ENTRYPOINT ["4alldbd", "--data-dir", "/data/db"]
