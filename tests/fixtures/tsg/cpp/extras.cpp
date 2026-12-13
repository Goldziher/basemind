int q() { return 1; }
int xs[] = {1};
constexpr int n = 2;
struct S {
  int m;
  int f() { return this->m; }
//                       ^ defined:
};
int g() {
  int a[n];
//      ^ defined: 3
  if (int x = n) { return 0; }
//            ^ defined: 3
  for (int xs : xs) { return 0; }
//              ^ defined: 2
  return ::q();
//         ^ defined: 1
}
