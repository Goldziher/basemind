struct s { int a; };
int s = 1;
int pick(void) {
  struct s inner;
//       ^ defined: 1
  return s + inner.a;
//       ^ defined: 2
//           ^ defined: 4
//                 ^ defined: 1
}
int shadow = 1;
int use_shadow(void) {
  int shadow = 2;
  return shadow;
//       ^ defined: 13
}
int use_global(void) { return shadow; }
//                            ^ defined: 11
