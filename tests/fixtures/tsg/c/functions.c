static int helper(int value) {
  return value * 2;
//       ^ defined: 1
}
int run(int count) {
  int total = 0;
  for (int i = 0; i < count; i++) {
//                ^ defined: 7
//                    ^ defined: 5
//                           ^ defined: 7
    total += helper(i);
//  ^ defined: 6
//           ^ defined: 1
//                  ^ defined: 7
  }
  return total;
//       ^ defined: 6
}
int forward(void) {
  return later();
//       ^ defined: 23
}
int later(void) { return 1; }
int proto(int x);
int use_proto(void) {
  return proto(1);
//       ^ defined:
}
int nested(int a) {
  if (a) {
    int b = a;
//          ^ defined: 29
    return b;
//         ^ defined: 31
  }
  return a;
//       ^ defined: 29
}
