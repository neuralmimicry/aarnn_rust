# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
ARG TARGET_PAGE_SIZE=4k
# webots.cloud builds this file to run the repository's worlds; it must start
# from a cyberbotics/webots.cloud image of the Webots release the worlds
# declare (R2027a). The cluster's Webots runs elsewhere (simulation_environment).
FROM cyberbotics/webots.cloud:R2027a-ubuntu26.04
ARG PROJECT_PATH=webots-project
ARG TARGET_PAGE_SIZE
LABEL org.opencontainers.image.page-size="${TARGET_PAGE_SIZE}"
RUN mkdir -p "$PROJECT_PATH"
COPY . "$PROJECT_PATH"

# OCI metadata (final stage) so GHCR links the package to its source repository.
LABEL org.opencontainers.image.source="https://github.com/neuralmimicry/aarnn_rust" \
      org.opencontainers.image.url="https://github.com/neuralmimicry/aarnn_rust" \
      org.opencontainers.image.description="Webots cloud simulation project image for AARNN embodied simulation" \
      org.opencontainers.image.vendor="NeuralMimicry"
