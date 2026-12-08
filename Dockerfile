FROM ubuntu:24.04@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391
# Release verification appends COPY ${TARGETARCH}/ /opt/app/ for both architectures.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data /opt/app \
    && chown 65532:65532 /data
WORKDIR /data
ENV TZ=UTC
ENV OXSHELF_LISTEN=0.0.0.0:8080
ENV OXSHELF_DATA_DIR=/data
EXPOSE 8080
VOLUME ["/data"]
USER 65532:65532
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 CMD ["/opt/app/oxshelf", "--healthcheck"]
ENTRYPOINT ["/opt/app/oxshelf"]
CMD ["serve"]
