namespace shapes {
int unit = 1;
int area(int side) {
  return side * unit;
//       ^ defined: 3
//              ^ defined: 2
}
}
namespace outer::inner {
int depth = 2;
}
int use_namespace() {
  return shapes::area(shapes::unit);
//       ^ defined: 1
}
class Counter {
  int count;
  int step;
 public:
  Counter(int start) : count(start) {}
//                           ^ defined: 20
  void add(int amount) {
    count += amount * step;
//  ^ defined: 17
//           ^ defined: 22
//                    ^ defined: 18
    bump();
//  ^ defined: 30
  }
  void bump() { count += 1; }
//              ^ defined: 17
};
