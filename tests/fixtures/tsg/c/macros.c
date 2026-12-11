#define LIMIT 10
#define SQUARE(x) ((x) * (x))
#ifdef LIMIT
//     ^ defined: 1
#endif
int clamp(int value) {
  return value > LIMIT ? LIMIT : value;
//               ^ defined: 1
//                       ^ defined: 1
}
int squared(int n) {
  return SQUARE(n);
//       ^ defined: 2
//              ^ defined: 11
}
#ifdef FAST
int mode = 1;
#else
int mode = 2;
#endif
int read_mode(void) {
  return mode;
//       ^ defined: 17, 19
}
