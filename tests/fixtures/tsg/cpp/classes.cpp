struct Point {
  int x;
  int y;
  int sum() const { return x + y; }
//                         ^ defined: 2
//                             ^ defined: 3
  int scaled(int k);
};
int Point::scaled(int k) {
//  ^ defined: 1
//         ^ defined: 7
  return (x + y) * k;
//        ^ defined: 2
//            ^ defined: 3
//                 ^ defined: 9
}
int total(Point p, Point *q) {
//        ^ defined: 1
//                 ^ defined: 1
  return p.x + q->y + p.sum();
//       ^ defined: 17
//         ^ defined: 2
//             ^ defined: 17
//                ^ defined: 3
//                    ^ defined: 17
//                      ^ defined: 4
}
int unknown(Point p) {
  return p.missing;
//         ^ defined:
}
int by_reference(Point &r) {
  return r.x;
//       ^ defined: 32
//         ^ defined: 2
}
int Point::sum_all() {
//         ^ defined:
  return x;
//       ^ defined: 2
}
