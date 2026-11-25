# The headless sppy server in a container.
#
#   docker build -f sppy-server.Dockerfile -t sppy-server .
#   docker run -d --name sppy -p 8740:8740 -v sppy:/sppy -v /srv/media:/media:ro sppy-server
#   docker exec sppy sppy-server --config /sppy/server.toml --data-dir /sppy/data print-tokens
#
# /sppy holds server.toml (optional; the host's folder changes are saved there) and
# data/ (tokens, playlist, position). Media folders are mounted anywhere, e.g. /media,
# and listed in server.toml by their path inside the container. See "Docker" in the README.

FROM rust:1-slim-trixie AS build
WORKDIR /src
COPY . .
# The toolchain of this image, not the one rust-toolchain.toml would download.
RUN rm rust-toolchain.toml
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --locked --profile dist -p sppy-server-cli \
    && cp target/dist/sppy-server /usr/local/bin/

FROM debian:trixie-slim
COPY --from=build /usr/local/bin/sppy-server /usr/local/bin/
# A named volume mounted at /sppy starts out owned by this user.
RUN useradd --uid 10001 --no-create-home --home-dir /sppy sppy \
    && mkdir -p /sppy/data && chown -R sppy:sppy /sppy
USER sppy
# Plain log lines for docker logs.
ENV NO_COLOR=1
VOLUME /sppy
EXPOSE 8740
# The server stops cleanly on Ctrl-C (SIGINT); docker stop sends SIGTERM otherwise.
STOPSIGNAL SIGINT
ENTRYPOINT ["sppy-server", "--config", "/sppy/server.toml", "--data-dir", "/sppy/data"]
CMD ["run"]
