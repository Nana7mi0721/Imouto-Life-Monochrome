FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS tools

ARG APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"
ARG RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
ARG APPIMAGETOOL_SHA256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
ARG RUNTIME_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /dl
RUN set -eu \
    && if [ -z "${APPIMAGETOOL_SHA256}" ]; then echo "error: APPIMAGETOOL_SHA256 must not be empty" >&2; exit 1; fi \
    && if [ -z "${RUNTIME_SHA256}" ]; then echo "error: RUNTIME_SHA256 must not be empty" >&2; exit 1; fi \
    && curl -fsSL -o appimagetool.AppImage "${APPIMAGETOOL_URL}" \
    && curl -fsSL -o runtime-x86_64 "${RUNTIME_URL}" \
    && echo "${APPIMAGETOOL_SHA256}  appimagetool.AppImage" | sha256sum -c - \
    && echo "${RUNTIME_SHA256}  runtime-x86_64" | sha256sum -c - \
    && chmod 0755 appimagetool.AppImage \
    && ./appimagetool.AppImage --appimage-extract \
    && mv squashfs-root /opt/appimagetool \
    && mkdir -p /opt/appimage \
    && mv runtime-x86_64 /opt/appimage/runtime-x86_64 \
    && chmod 0644 /opt/appimage/runtime-x86_64 \
    && test -f /opt/appimagetool/usr/bin/appimagetool \
    && test ! -L /opt/appimagetool/usr/bin/appimagetool \
    && chmod 0755 /opt/appimagetool/usr/bin/appimagetool

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c

# Include `file` alongside packaging tools; appimagetool requires it for ELF/icon inspection.
RUN apt-get update && apt-get install -y --no-install-recommends \
      python3 git binutils desktop-file-utils squashfs-tools libglib2.0-0 zlib1g file \
    && rm -rf /var/lib/apt/lists/*

COPY --from=tools /opt/appimagetool /opt/appimagetool
COPY --from=tools /opt/appimage/runtime-x86_64 /opt/appimage/runtime-x86_64
COPY package-in-container.sh /usr/local/bin/package-in-container.sh
RUN chmod 0755 /usr/local/bin/package-in-container.sh

ENV APPIMAGETOOL=/opt/appimagetool/usr/bin/appimagetool
ENV APPIMAGETOOL_RUNTIME_FILE=/opt/appimage/runtime-x86_64
ENV LC_ALL=C.UTF-8

ENTRYPOINT ["/usr/local/bin/package-in-container.sh"]
