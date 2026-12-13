int shared = 1;
struct Base { int shared; int base_only; };
struct Derived : Base {
  int own;
  int get() { return own + shared + base_only; }
//                   ^ defined: 4
//                         ^ defined:
//                                  ^ defined:
};
struct Plain {
  int a;
  int get() { return a + shared; }
//                   ^ defined: 11
//                       ^ defined: 1
};
int free_function(Derived d) {
  return d.own + d.get();
//       ^ defined: 16
//         ^ defined: 4
//               ^ defined: 16
//                 ^ defined: 5
}
