namespace util {
int helper(int v) {
  return v + 1;
//       ^ defined: 2
}
int limit = 10;
int capped(int v) {
  return helper(v) < limit ? v : limit;
//       ^ defined: 2
//              ^ defined: 7
//                   ^ defined: 6
//                           ^ defined: 7
//                               ^ defined: 6
}
}
namespace other {
int helper(int v) { return v; }
}
int use(void) {
  int a = util::helper(1);
//        ^ defined: 1
//              ^ defined: 2
  int b = other::helper(2);
//        ^ defined: 16
//               ^ defined: 17
  return a + b + util::limit + util::missing;
//                     ^ defined: 6
//                                   ^ defined:
}
int shadow(void) {
  int helper = 3;
  return helper + util::helper(helper);
//       ^ defined: 31
//                      ^ defined: 2
//                             ^ defined: 31
}
int unqualified(void) { return helper(1); }
//                             ^ defined:
