# --- path: run/main.sh ---
source ./lib/util.sh
. ./lib/extra.sh

build_all
#^ defined: 19
base_log
#^ defined: 29
shadowed
#^ defined: 11
shadowed() { :; }
extra_task
#^ defined: 26
missing_command
#^ defined:
# --- path: run/lib/util.sh ---
source ./base.sh

build_all() {
  base_log
  # ^ defined: 29
}

# --- path: run/lib/extra.sh ---
shadowed() { :; }
extra_task() { :; }

# --- path: run/lib/base.sh ---
base_log() { :; }
