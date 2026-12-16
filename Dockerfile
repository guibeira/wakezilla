FROM rust:bookworm AS builder

WORKDIR /build

RUN apt-get update && apt-get install -y \
    make \
    libssl-dev \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

COPY Makefile .
RUN make dependencies

COPY . .
RUN make build


FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y ca-certificates tzdata && rm -rf /var/lib/apt/lists/*

RUN mkdir -p /opt/wakezilla
ENV WAKEZILLA__STORAGE__MACHINES_DB_PATH=/opt/wakezilla/machines.json

WORKDIR /opt/wakezilla

EXPOSE 3000

ENTRYPOINT ["wakezilla"]
CMD ["proxy-server"]

FROM runtime AS release-image
ARG TARGETARCH
COPY --from=wakezilla-release /${TARGETARCH}/wakezilla /usr/local/bin/wakezilla

FROM runtime AS local-image
COPY --from=builder /build/target/release/wakezilla /usr/local/bin/wakezilla
