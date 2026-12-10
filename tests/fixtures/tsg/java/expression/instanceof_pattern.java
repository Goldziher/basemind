class A {
  boolean ok(Object o) {
    if (o instanceof String s) {
      s.length();
//    ^ defined: 3
    }
    return o instanceof String t && t.isEmpty();
//                                  ^ defined: 7
  }
  int pick(Object o) {
    return o instanceof String u ? u.length() : 0;
//                                 ^ defined: 11
  }
  void chain(Object o) {
    if (o instanceof String v && v.isEmpty() && v.length() > 0) {
      v.length();
//    ^ defined: 15
    }
  }
  void negated(Object o) {
    if (!(o instanceof String w)) {
      return;
    }
    w.length();
//  ^ defined:
  }
}

record Point(int a, int b) {}

class B {
  int sum(Object o) {
    if (o instanceof Point(int x, int y)) {
      return x + y;
//           ^ defined: 33
//               ^ defined: 33
    }
    return 0;
  }
}
