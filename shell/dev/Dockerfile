FROM debian:sid@sha256:06889db0e48042b40d026b4505858812e4cb29f5cf7822189bb5be6522b4bee0
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential pkg-config ca-certificates cargo rustc \
        libwayland-dev libxkbcommon-dev libegl-dev libgles-dev libgbm-dev \
        libudev-dev libinput-dev libseat-dev libdisplay-info-dev \
        libwpewebkit-2.0-dev glib-networking \
        libx11-xcb1 libxkbcommon-x11-0 libxcursor1 libxrandr2 libxi6 libgl1-mesa-dri libegl-mesa0 \
        xvfb x11vnc xdotool imagemagick weston foot fonts-dejavu-core \
        xwayland libxcb1-dev libxcb-cursor-dev clang libclang-dev \
    && rm -rf /var/lib/apt/lists/*
ENV XDG_RUNTIME_DIR=/run/user/0 DISPLAY=:1 CARGO_HOME=/cargo
RUN mkdir -p -m 0700 /run/user/0
WORKDIR /shell
COPY start.sh /usr/local/bin/start
ENTRYPOINT ["start"]
