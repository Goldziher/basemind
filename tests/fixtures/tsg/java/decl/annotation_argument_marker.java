@interface B {}
@interface C { B value(); }
@C(@B)
class A {
  int g(int x) {
    return x;
    //     ^ defined: 5
  }
}
