enum Level {
    LOW;
    private int rank;
    int rank() {
        return rank;
//             ^ defined: 3
    }
    int again() {
        return this.rank;
//             ^ defined: 1
//                  ^ defined: 3
    }
}

record P(int x) {
    int twice() {
        return x * 2;
//             ^ defined: 15
    }
    int again() {
        return this.x;
//                  ^ defined: 15
    }
}

interface Walker {
    int pace();
    default int twice() {
        return pace() + pace();
//             ^ defined: 27
//                      ^ defined: 27
    }
}
