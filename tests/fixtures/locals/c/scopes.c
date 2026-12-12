int total;
static int helper(int value) {
  return value + total;
//       ^ defined: 2
//               ^ defined: 1
}
int run(int n, char *names[]) {
  int acc = 0;
  for (int i = 0; i < n; i++) {
//                ^ defined: 9
//                    ^ defined: 7
    acc += helper(i);
//  ^ defined: 8
//         ^ defined: 2
//                ^ defined: 9
  }
  return acc + names[0][0];
//       ^ defined: 8
//             ^ defined: 7
}
void use_params(int (*callback)(int arg), int arg) {
  callback(arg);
//^ defined: 21
//         ^ defined: 21
}
int prototype(int arg);
int after_prototype(void) {
  return arg;
//       ^ defined:
}
