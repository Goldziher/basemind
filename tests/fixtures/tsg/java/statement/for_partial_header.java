class F {
  void g(int n) {
    for (int i = 0; i < n;) {
      int j = i;
//            ^ defined: 3
    }
    int k = 0;
    for (; k < n;) {
      int l = k;
//            ^ defined: 7
    }
    for (int p = 0; ; p++) {
      int q = p;
//            ^ defined: 12
    }
  }
}
