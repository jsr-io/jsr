#!/bin/sh
set -e
registry_api setup
mkdir -p data/cache
exec workerd serve --experimental config.capnp
