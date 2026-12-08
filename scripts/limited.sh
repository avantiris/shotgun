#!/usr/bin/env bash
# limited.sh <command...>: runs a command in a cgroup of its own that may
# use three cores' worth of time and 3 GB of memory, without swap (feedback
# F19.5: the user works on this machine while builds and tests run).
# What does not fit is stopped by the kernel instead of pushing the
# desktop out of memory. Everything automated goes through this:
#   bash scripts/limited.sh nix develop --command bash scripts/check.sh
# LIMIT_CPU (percent, 300) and LIMIT_MEM (3G) change the limits.
# As many compilers and tests at once as there are cores to run them on:
# sixteen at once would not fit into the memory.
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}" NEXTEST_TEST_THREADS="${NEXTEST_TEST_THREADS:-3}"
exec systemd-run --user --scope --quiet --collect \
  -p "CPUQuota=${LIMIT_CPU:-300}%" -p "MemoryMax=${LIMIT_MEM:-3G}" -p MemorySwapMax=0 \
  -- "$@"
