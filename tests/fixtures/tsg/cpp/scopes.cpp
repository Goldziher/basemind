int total(int *items, int size) {
  int sum = 0;
  for (int &element : items) {
//                    ^ defined: 1
    sum += element;
//  ^ defined: 2
//         ^ defined: 3
  }
  auto add = [sum](int extra) { return sum + extra; };
//            ^ defined: 2
//                                     ^ defined: 2
//                                           ^ defined: 9
  if (int found = size; found > 0) {
//                ^ defined: 1
//                      ^ defined: 13
    return found + add(1);
//         ^ defined: 13
//                 ^ defined: 9
  }
  while (int n = size) {
//               ^ defined: 1
    return n;
//         ^ defined: 20
  }
  return found;
//       ^ defined:
}
void guarded() {
  try {
    run();
//  ^ defined:
  } catch (const int &failure) {
    report(failure);
//         ^ defined: 32
  }
}
int shadow = 1;
int pick() {
  int shadow = 2;
  return shadow;
//       ^ defined: 39
}
int global_use() { return shadow; }
//                        ^ defined: 37
int pair_sum() {
  auto [left, right] = make_pair();
  return left + right;
//       ^ defined: 46
//              ^ defined: 46
}
