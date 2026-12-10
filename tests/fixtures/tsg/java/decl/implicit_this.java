enum Level {
    LOW;
    private int rank;
    int rank() {
        return rank;
//             ^ defined: 3
    }
    int again() {
        return this.rank;
//                  ^ defined: 3
    }
}

record P(int x) {
    int twice() {
        return x * 2;
//             ^ defined: 14
    }
    int again() {
        return this.x;
//                  ^ defined: 14
    }
}

interface Walker {
    int pace();
    default int twice() {
        return pace() + pace();
//             ^ defined: 26
//                      ^ defined: 26
    }
}
