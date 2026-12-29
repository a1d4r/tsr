# Takes the static binaries of dist/build.sh, so no emulation is needed for another platform:
#   dist/build.sh && docker build -t tsr .
FROM scratch AS amd64
COPY target/dist/tsr-linux-x86_64 /tsr

FROM scratch AS arm64
COPY target/dist/tsr-linux-aarch64 /tsr

ARG TARGETARCH
FROM ${TARGETARCH}
LABEL org.opencontainers.image.title="TSR" \
      org.opencontainers.image.description="Streaming torrent server with the TorrServer API" \
      org.opencontainers.image.licenses="GPL-3.0-or-later"
COPY LICENSE NOTICE LICENSES /licenses/
# By number: Kubernetes cannot tell whether a name is root. WORKDIR creates /data for this user,
# and a new volume takes its owner from there.
USER 65532:65532
WORKDIR /data
VOLUME /data
ENV TSR_DIR=/data TSR_DOWNLOADS=/data/downloads TSR_LISTEN=0.0.0.0:8090
EXPOSE 8090
STOPSIGNAL SIGTERM
ENTRYPOINT ["/tsr"]
