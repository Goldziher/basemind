int level = 1;
int count = 2;
int read_level(void) {
  int level = 10;
  {
    int level = 100;
    count += level;
//  ^ defined: 2
//           ^ defined: 6
  }
  return level + count;
//       ^ defined: 4
//               ^ defined: 2
}
int later(void) {
  int first = early;
//            ^ defined: 18
  int early = 3;
  return first + early;
//       ^ defined: 16
//               ^ defined: 18
}
int labels(int out) {
  goto out;
//     ^ defined: 26
  out: return 0;
}
