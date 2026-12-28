import 'package:shapes/shapes.dart' as shapes;
const limit = 10;
int counter = 0;
int bump(int step, [int extra = 1]) {
  counter += step + extra;
//^ defined: 3
//           ^ defined: 4
//                  ^ defined: 4
  return counter;
//       ^ defined: 3
}
void loops(List<int> items) {
  var total = 0;
  for (var i = 0; i < items.length; i++) {
//                ^ defined: 14
//                    ^ defined: 12
    total += items[i] + limit;
//  ^ defined: 13
//           ^ defined: 12
//                 ^ defined: 14
//                      ^ defined: 2
  }
  for (final item in items) {
//                   ^ defined: 12
    total += item;
//           ^ defined: 23
  }
  try {
    run();
  } catch (error, trace) {
    print(error);
//        ^ defined: 30
  }
  var add = (int left, right) => left + right + total;
//                               ^ defined: 34
//                                      ^ defined: 34
//                                              ^ defined: 13
  void inner(int n) { print(n); }
//                          ^ defined: 38
  inner(total);
//^ defined: 38
  shapes.draw(total);
//^ defined: 1
}

class ScopeExample {
  int first(int value) => value;
//                        ^ defined: 47
  int second(int value) => value;
//                         ^ defined: 49
}

extension ScopeExampleExtension on int {
  int extra(int value) => value;
//                        ^ defined: 54
}
