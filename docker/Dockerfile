FROM alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e

# Create directories before COPY applies the notice files' 0644 mode.
RUN apk add --no-cache ca-certificates=20261020-r0 \
 && mkdir -p /usr/share/doc/rustdesk-server-starry \
 && chmod 0755 /usr/share/doc /usr/share/doc/rustdesk-server-starry

COPY --chmod=644 LICENSE Starry-Cargo.txt /usr/share/doc/rustdesk-server-starry/

ARG TARGETARCH
COPY --chmod=755 ${TARGETARCH}/hbbs /usr/bin/hbbs
COPY --chmod=755 ${TARGETARCH}/hbbr /usr/bin/hbbr
COPY --chmod=755 ${TARGETARCH}/rustdesk-utils /usr/bin/rustdesk-utils
COPY --chmod=755 ${TARGETARCH}/starry-control-agent /usr/bin/starry-control-agent

ENV HOME=/root

WORKDIR /root
VOLUME ["/root"]

EXPOSE 21115 21116 21116/udp 21117 21118 21119

CMD ["hbbs", "--starry-config=/root/starry/config.yaml"]
