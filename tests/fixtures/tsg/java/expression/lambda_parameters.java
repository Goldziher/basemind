class L {
  void f() {
    (a, b) -> f(a, b);
//              ^ defined: 3
//                 ^ defined: 3
  }
}
