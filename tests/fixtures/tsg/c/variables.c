int level = 1;
int early = 0;
int read(void) {
  int level = 10;
  {
    int level = 100;
    level += 1;
//  ^ defined: 6
  }
  return level;
//       ^ defined: 4
}
int sequence(void) {
  int first = early;
//            ^ defined: 2
  int early = 3;
  return first + early;
//       ^ defined: 14
//               ^ defined: 16
}
int self_reference(void) {
  int self = self + 1;
//           ^ defined: 22
  return self;
//       ^ defined: 22
}
int shadows_param(int arg) {
  {
    int arg = 5;
    arg += 1;
//  ^ defined: 29
  }
  return arg;
//       ^ defined: 27
}
int after_block(void) {
  { int hidden = 1; }
  return hidden;
//       ^ defined:
}
int use_global(void) { return level; }
//                            ^ defined: 1
