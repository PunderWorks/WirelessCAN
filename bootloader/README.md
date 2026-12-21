# The WirelessCAN bootloader

ESP-IDF's second-stage bootloader, built with application rollback enabled, and the two-slot
partition table. Both are needed for firmware updates over CAN
([docs/firmware.md](../docs/firmware.md#firmware-update)). espflash's bundled bootloaders don't
have rollback.

This folder is a minimal ESP-IDF project. It exists only to build `bootloader.bin`, and its stub app
is never flashed. The settings are in `sdkconfig.defaults`:
- rollback on;
- 4 MB flash in DIO mode;
- the custom partition table `partitions.csv`.

## Building it

You need ESP-IDF v6.1.1. Building the bootloader is rare: only when its settings change, or to move
to a newer ESP-IDF.

1. Install ESP-IDF v6.1.1 for the ESP32-C3, following Espressif's
   [get started guide](https://docs.espressif.com/projects/esp-idf/en/v6.1.1/esp32c3/get-started/).
   On macOS its installer doesn't provide CMake or Ninja, so get those from Homebrew first:

   ```
   brew install cmake ninja
   git clone -b v6.1.1 --recursive https://github.com/espressif/esp-idf.git ~/esp/esp-idf
   cd ~/esp/esp-idf && ./install.sh esp32c3
   ```

2. In a new terminal, set up the environment, then build from this folder:

   ```
   . ~/esp/esp-idf/export.sh
   cd bootloader
   idf.py set-target esp32c3
   idf.py bootloader
   ```

   `set-target` writes `sdkconfig` from `sdkconfig.defaults`.

3. Check that `sdkconfig` has the settings, then copy the binary here:

   ```
   grep -E "APP_ROLLBACK_ENABLE|FLASHMODE_DIO=|FLASHSIZE_4MB|PARTITION_TABLE_CUSTOM=" sdkconfig
   cp build/bootloader/bootloader.bin bootloader.bin
   ```

4. Commit `bootloader.bin` and `sdkconfig` together. `build/` is ignored.

The firmware build reads `sdkconfig`: without `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE=y` the board
refuses updates over CAN, since a bad image could never roll back.

## Flashing

`cargo flash` uses this bootloader and partition table (through `espflash.toml`). It also erases
`otadata` on every USB flash. Without that, after a CAN update has selected `ota_1`, a USB flash
would write `ota_0` while the bootloader kept starting `ota_1`.

The first flash with this table moves a board from espflash's default table. The settings record
stays where it is (`nvs` still starts at 0x9000), so saved settings survive.
