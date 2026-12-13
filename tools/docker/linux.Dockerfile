# Сборочное окружение Linux (Fedora 44): GTK/WebKitGTK -devel, Rust, Node для tauri-cli.
FROM fedora:44

RUN dnf -y install --setopt=install_weak_deps=False \
        gcc gcc-c++ make pkgconf-pkg-config file curl git xz \
        webkit2gtk4.1-devel gtk3-devel libayatana-appindicator-gtk3-devel librsvg2-devel openssl-devel \
        rpm-build nodejs npm \
    && dnf clean all

ENV RUSTUP_HOME=/opt/rustup \
    PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | CARGO_HOME=/opt/cargo sh -s -- -y --profile minimal --no-modify-path -c clippy -c rustfmt \
    && chmod -R a+rwX /opt/rustup /opt/cargo

# Реестр и target лежат в именованных томах (см. tools/build-linux.sh).
ENV CARGO_HOME=/cache/cargo \
    CARGO_TARGET_DIR=/cache/target \
    npm_config_cache=/cache/npm
WORKDIR /src
