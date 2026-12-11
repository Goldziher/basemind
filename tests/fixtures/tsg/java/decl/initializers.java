class A {
  static int k = 1;
  static {
    int y = k;
//          ^ defined: 2
  }
  int m = 4;
  {
    int z = m;
//          ^ defined: 7
  }
}
