FROM debian:bookworm-slim AS tools

ARG APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"
ARG RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64"
ARG APPIMAGETOOL_SHA256=""
ARG RUNTIME_SHA256=""

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /dl
RUN curl -fsSL -o appimagetool.AppImage "${APPIMAGETOOL_URL}" \
    && curl -fsSL -o runtime-x86_64 "${RUNTIME_URL}" \
    && if [ -n "${APPIMAGETOOL_SHA256}" ]; then echo "${APPIMAGETOOL_SHA256}  appimagetool.AppImage" | sha256sum -c -; fi \
    && if [ -n "${RUNTIME_SHA256}" ]; then echo "${RUNTIME_SHA256}  runtime-x86_64" | sha256sum -c -; fi \
    && chmod 0755 appimagetool.AppImage \
    && ./appimagetool.AppImage --appimage-extract \
    && mv squashfs-root /opt/appimagetool \
    && mkdir -p /opt/appimage \
    && mv runtime-x86_64 /opt/appimage/runtime-x86_64 \
    && chmod 0644 /opt/appimage/runtime-x86_64 \
    && test -f /opt/appimagetool/usr/bin/appimagetool \
    && test ! -L /opt/appimagetool/usr/bin/appimagetool \
    && chmod 0755 /opt/appimagetool/usr/bin/appimagetool

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
      python3 git binutils desktop-file-utils squashfs-tools libglib2.0-0 zlib1g \
    && rm -rf /var/lib/apt/lists/*

# appimagetool requires the `file` command for ELF/icon inspection.
RUN apt-get update && apt-get install -y --no-install-recommends file \
    && rm -rf /var/lib/apt/lists/*

COPY --from=tools /opt/appimagetool /opt/appimagetool
COPY --from=tools /opt/appimage/runtime-x86_64 /opt/appimage/runtime-x86_64
COPY package-in-container.sh /usr/local/bin/package-in-container.sh
RUN chmod 0755 /usr/local/bin/package-in-container.sh

ENV APPIMAGETOOL=/opt/appimagetool/usr/bin/appimagetool
ENV APPIMAGETOOL_RUNTIME_FILE=/opt/appimage/runtime-x86_64
ENV LC_ALL=C.UTF-8

ENTRYPOINT ["/usr/local/bin/package-in-container.sh"]
