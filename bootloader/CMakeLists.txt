# A minimal ESP-IDF project, used only to build the second-stage bootloader with application
# rollback enabled (README.md). The app it would build is a stub and is never flashed.
cmake_minimum_required(VERSION 3.22)
include($ENV{IDF_PATH}/tools/cmake/project.cmake)
project(wcan_bootloader)
