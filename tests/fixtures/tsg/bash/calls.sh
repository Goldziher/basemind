build() {
  compile
#   ^ defined: 6
}

compile() { :; }
build && compile
# ^ defined: 1
#          ^ defined: 6
helper() { build; compile; }
#            ^ defined: 1
helper | cat
# ^ defined: 10
