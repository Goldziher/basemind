outer() {
  local name=1
  inner
}
inner() {
  echo "$name"
#        ^ defined: 2
}
