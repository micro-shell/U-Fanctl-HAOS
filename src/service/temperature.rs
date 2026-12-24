name: Publish Rust U-Fanctl dry-run

on:
  workflow_dispatch:

permissions:
  contents: read
  packages: write

jobs:
  publish:
    name: Build and publish v0.2.6
    runs-on: ubuntu-latest

    steps:
      - name: Checkout add-on repository
        uses: actions/checkout@v4

      - name: Checkout Rust source
        uses: actions/checkout@v4
        with:
          repository: micro-shell/U-Fanctl-HAOS
          ref: main
          path: source

      - name: Record Rust source revision
        shell: bash
        run: |
          echo "Rust source commit:"
          git -C source rev-parse HEAD

      - name: Verify release version
        shell: bash
        run: |
          grep -Eq '^version: "0\.2\.6"$' \
            ufanctl-rust-dryrun/config.yaml

          grep -Eq '^homeassistant_api: true$' \
            ufanctl-rust-dryrun/config.yaml

      - name: Enforce hardware safety locks
        shell: bash
        run: |
          set -euo pipefail

          grep -Eq \
            'const ALLOW_HARDWARE_WRITES: bool = false;' \
            source/src/hardware/fan_i2c.rs

          grep -Eq \
            'const ALLOW_ATA_SG_IO: bool = false;' \
            source/src/hardware/disk_ata.rs

          if grep -Eq \
            'const ALLOW_HARDWARE_WRITES: bool = true;' \
            source/src/hardware/fan_i2c.rs; then
            echo "ERROR: Hardware writes enabled"
            exit 1
          fi

          if grep -Eq \
            'const ALLOW_ATA_SG_IO: bool = true;' \
            source/src/hardware/disk_ata.rs; then
            echo "ERROR: ATA SG_IO enabled"
            exit 1
          fi

          echo "Hardware safety locks verified"

      - name: Verify HA read-only integration
        shell: bash
        run: |
          set -euo pipefail

          test -f \
            source/src/hardware/ha_disk_temperature.rs

          grep -q \
            'pub mod ha_disk_temperature;' \
            source/src/hardware/mod.rs

          grep -q \
            'HomeAssistantDiskSensor::new' \
            source/src/main.rs

          grep -q \
            'new_display_only' \
            source/src/main.rs

          grep -q \
            'new_display_only' \
            source/src/service/temperature.rs

          grep -q \
            'SUPERVISOR_TOKEN' \
            source/src/hardware/ha_disk_temperature.rs

          echo "HA read-only integration verified"

      - name: Verify configurable disk entities
        shell: bash
        run: |
          set -euo pipefail

          for field in \
            ssd_temperature_entity \
            ssd_standby_entity \
            hdd_temperature_entity \
            hdd_standby_entity
          do
            grep -q "^  ${field}:" \
              ufanctl-rust-dryrun/config.yaml
          done

          echo "Disk entity configuration verified"

      - name: Set up Docker Buildx
        uses: docker/setup-buildx-action@v3

      - name: Log in to GHCR
        uses: docker/login-action@v3
        with:
          registry: ghcr.io
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}

      - name: Build and push v0.2.6
        uses: docker/build-push-action@v6
        with:
          context: .
          file: ./ufanctl-rust-dryrun/Dockerfile
          platforms: linux/amd64
          push: true
          tags: ghcr.io/micro-shell/ufanctl-rust-dryrun:0.2.6
          provenance: true
