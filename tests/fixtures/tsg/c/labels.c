int jump(int out) {
  goto out;
//     ^ defined: 4
  out: return out;
//            ^ defined: 1
}
int other(void) {
  goto done;
//     ^ defined: 10
  done: return 0;
}
