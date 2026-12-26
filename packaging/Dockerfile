FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl dpkg-dev gcc libc6-dev \
    && curl -sSf https://sh.rustup.rs | RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo sh -s -- -y --profile minimal
ENV RUSTUP_HOME=/opt/rustup PATH=/opt/cargo/bin:$PATH
