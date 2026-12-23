# Koksha server image, for those who prefer their own image to the released program.
FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p koksha-server

FROM debian:trixie-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home /data koksha \
 && mkdir -p /data && chown koksha /data
COPY --from=build /src/target/release/koksha-server /usr/local/bin/koksha-server
USER koksha
ENV KOKSHA_BIND=0.0.0.0:3000 \
    KOKSHA_DATA_DIR=/data
VOLUME /data
EXPOSE 3000
ENTRYPOINT ["koksha-server"]
