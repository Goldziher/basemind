class C {
  C(int a) {
    int b = a;
//          ^ defined: 2
  }
  C(String... rest) {
    int n = rest;
//          ^ defined: 6
  }
}
