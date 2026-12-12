#define LIMIT 10
#define TWICE(x) ((x) + (x))
#define UNUSED(argument) (void) argument
#ifdef LIMIT
#endif
int clamp(int value) {
  return value > LIMIT ? LIMIT : value;
//       ^ defined: 6
//               ^ defined: 1
}
int doubled(int x) {
  return TWICE(x);
//       ^ defined: 2
//             ^ defined: 11
}
