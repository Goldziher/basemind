first() {
  local shared=1
  worker
}
second() {
  local shared=2
  worker
}
worker() {
  echo "$shared"
#        ^ defined: 2, 6
}
