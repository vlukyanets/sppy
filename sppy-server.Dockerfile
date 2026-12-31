# The headless sppy server in a container.
#
#   docker build -f sppy-server.Dockerfile -t sppy-server .
#   docker run -d --name sppy -p 8740:8740 -v sppy:/sppy -v /srv/media:/media:ro sppy-server
#   docker logs sppy      # the invite and host links, printed on every start
#
# /sppy holds server.toml (optional; the host's folder changes are saved there) and
# data/ (tokens, playlist, position). Media folders are mounted anywhere, e.g. /media,
# and listed in server.toml by their path inside the container. See "Docker" in the README.

# A static musl build: the server needs nothing from the system (no TLS, no user
# lookups), so the image holds the program alone.
# By digest, as the actions are: what is built from cannot change unseen. Dependabot
# proposes newer ones.
FROM rust:1-alpine@sha256:8d4d01b8a90fa378730b35ca7a07c6dae02c95a3b4ca5e4905807206f26ae997 AS build
WORKDIR /src
COPY . .
# The toolchain of this image, not the one rust-toolchain.toml would download.
RUN rm rust-toolchain.toml
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo fetch --locked \
    && cargo build --locked --profile dist -p sppy-server-cli \
    && cp target/dist/sppy-server /usr/local/bin/ \
    && mkdir -p /sppy/data

FROM scratch
COPY --from=build /usr/local/bin/sppy-server /usr/local/bin/
# A named volume mounted at /sppy starts out owned by the user the server runs as.
COPY --from=build --chown=10001:10001 /sppy /sppy
USER 10001:10001
# Plain log lines for docker logs.
ENV NO_COLOR=1
VOLUME /sppy
EXPOSE 8740
# The server stops cleanly on Ctrl-C (SIGINT); docker stop sends SIGTERM otherwise.
STOPSIGNAL SIGINT
ENTRYPOINT ["/usr/local/bin/sppy-server", "--config", "/sppy/server.toml", "--data-dir", "/sppy/data"]
CMD ["run"]
