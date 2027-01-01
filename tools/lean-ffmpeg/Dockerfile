FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

# Match the Debian archive snapshot recorded in the pinned base image's
# debian.sources comments (20261218T000000Z). HTTP avoids needing
# ca-certificates before the package install step.
RUN rm -f /etc/apt/sources.list.d/debian.sources \
    && printf '%s\n' \
        'Types: deb' \
        'URIs: http://snapshot.debian.org/archive/debian/20261218T000000Z' \
        'Suites: trixie trixie-updates' \
        'Components: main' \
        'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
        '' \
        'Types: deb' \
        'URIs: http://snapshot.debian.org/archive/debian-security/20261218T000000Z' \
        'Suites: trixie-security' \
        'Components: main' \
        'Signed-By: /usr/share/keyrings/debian-archive-keyring.pgp' \
        > /etc/apt/sources.list.d/debian.sources \
    && for attempt in 1 2 3 4 5; do \
           if apt-get -o Acquire::Check-Valid-Until=false update \
              && apt-get install -y --no-install-recommends \
                   binutils-mingw-w64-x86-64 \
                   build-essential \
                   ca-certificates \
                   curl \
                   file \
                   gcc-mingw-w64-x86-64-win32 \
                   meson \
                   mingw-w64-x86-64-dev \
                   nasm \
                   ninja-build \
                   pkg-config \
                   xz-utils; then \
               break; \
           fi; \
           if [ "$attempt" = "5" ]; then \
               echo "apt-get failed after 5 attempts" >&2; \
               exit 1; \
           fi; \
           echo "apt-get failed (attempt $attempt); retrying in $((attempt * 5))s" >&2; \
           sleep $((attempt * 5)); \
       done \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /work
