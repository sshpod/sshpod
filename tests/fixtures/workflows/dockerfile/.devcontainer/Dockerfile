FROM mcr.microsoft.com/devcontainers/rust@sha256:b7d424781c0e8b5b2897f0c57cb69a15675cc2bbd260be24dce6e0672914830e
COPY hello.rs /opt/hello.rs
RUN rustc /opt/hello.rs -o /usr/local/bin/hello-sshpod
