template <typename T, int N>
T first(T item) {
  T copy = item;
//^ defined: 1
//         ^ defined: 2
  return copy;
//       ^ defined: 3
}
int call_template() {
  return first(3);
//       ^ defined: 2
}
template <typename T>
class Box {
  T held;
};
static Box<int> boxed;
//     ^ defined: 14
using Number = int;
static Number answer = 42;
//     ^ defined: 19
int collect(int *items, int size) {
  int sum = 0;
  for (auto &element : items) {
    sum += element;
//  ^ defined: 23
//         ^ defined: 24
  }
  auto adder = [sum](int extra) { return sum + extra; };
//                                       ^ defined: 23
//                                             ^ defined: 29
  auto [left, right] = make_pair();
  return left + right + adder(size);
//       ^ defined: 32
//              ^ defined: 32
//                      ^ defined: 29
//                            ^ defined: 22
}
void guarded() {
  try {
    run();
  } catch (const Failure &failure) {
    report(failure);
//         ^ defined: 42
  }
  if (int found = lookup(); found) {
//                          ^ defined: 46
  }
}
