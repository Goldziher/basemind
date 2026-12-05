package generic

type Stringer interface {
    String() string
}

type Stack[T any] struct {
    items []T
//          ^ defined: 7
    top   T
}

func (s *Stack[T]) Push(v T) {
    s.items = append(s.items, v)
//  ^ defined: 13
//    ^ defined: 8
//                            ^ defined: 13
    var zero T
//           ^ defined: 13
    s.top = zero
//    ^ defined: 10
//          ^ defined: 18
}

func Map[T, U any](xs []T, f func(T) U) []U {
//                      ^ defined: 25
    var out []U
//            ^ defined: 25
    for _, x := range xs {
//                    ^ defined: 25
        out = append(out, f(x))
//      ^ defined: 27
//                        ^ defined: 25
//                          ^ defined: 29
    }
    return out
//         ^ defined: 27
}

func Show[T Stringer](v T) {
//          ^ defined: 3
    v.String()
//  ^ defined: 40
//    ^ defined: 4
}

func use() {
    s := Stack[int]{}
//       ^ defined: 7
    s.Push(1)
//  ^ defined: 48
//    ^ defined: 13
}
