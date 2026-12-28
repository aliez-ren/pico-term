# shellcheck shell=bash disable=SC2034
# For the other scripts, with their ROOT_DIR: sets SIM and MKCARD to the emulator and what makes SD cards
# for it.
# PICOCALC_SIM_BUILD: a build folder of your own picocalc-sim to use instead.
if [[ -n "${PICOCALC_SIM_BUILD:-}" ]]; then
  SIM="$PICOCALC_SIM_BUILD/picocalc-sim"
  MKCARD="$PICOCALC_SIM_BUILD/tools/mkcard/picocalc-sim-mkcard"
else
  sim_package="$(nix build "$ROOT_DIR#picocalc-sim" --no-link --print-out-paths)"
  SIM="$sim_package/bin/picocalc-sim"
  MKCARD="$sim_package/bin/picocalc-sim-mkcard"
fi
