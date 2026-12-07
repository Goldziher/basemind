import java.util.List;

class Base {
    int inherited;
    void helper() {}
}

class Precision extends Base {
    int value;
    List<String> items;

    int value() {
        return value;
//             ^ defined: 9
    }

    void params(int value) {
        use(value);
//          ^ defined: 17
        this.value = value;
//           ^ defined: 9
//                   ^ defined: 17
    }

    void locals() {
        int value = 1;
        use(value);
//          ^ defined: 26
        {
            int inner = 2;
            use(inner);
//              ^ defined: 30
        }
        use(inner);
//          ^ defined:
    }

    void loops() {
        for (int i = 0; i < 3; i++) {
            use(i);
//              ^ defined: 39
        }
        use(i);
//          ^ defined:
        for (String s : items) {
            use(s);
//              ^ defined: 45
        }
    }

    void lambdas() {
        Runnable r = () -> use(value);
//                             ^ defined: 9
        java.util.function.Function<Integer, Integer> f = value -> value + 1;
//                                                                 ^ defined: 54
    }

    void catches() {
        try {
            use(1);
        } catch (RuntimeException e) {
            use(e);
//              ^ defined: 61
        }
        use(e);
//          ^ defined:
    }

    void inheritance() {
        use(inherited);
//          ^ defined: 4
        helper();
//      ^ defined: 5
        use(helper);
//          ^ defined:
    }

    void typeNames() {
        int Precision = 1;
        use(Precision);
//          ^ defined: 79
        List<String> copy = items;
//      ^ defined: 1
//                          ^ defined: 10
    }

    void use(Object o) {}
}
