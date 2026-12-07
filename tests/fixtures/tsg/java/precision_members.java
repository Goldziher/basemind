interface Shape {
    double area();
}

class Outer {
    int count;
    static int total;

    class Inner {
        int count;
        int get() { return count; }
//                         ^ defined: 10
        int up() { return total; }
//                        ^ defined: 7
    }

    enum Color { RED, GREEN }

    Color pick() { return Color.RED; }
//                        ^ defined: 17

    double use(Shape s) { return s.area(); }
//                               ^ defined: 22
//                                 ^ defined: 2

    <T> T id(T item) { return item; }
//                            ^ defined: 26

    static void bump() { total++; }
//                       ^ defined: 7

    int area() { return count; }
    int shadow() { int area = area(); return area; }
//                            ^ defined: 32
//                                           ^ defined: 33
}
