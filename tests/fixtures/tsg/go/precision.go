package main

import str "strings"

var total = 0

type Node struct {
    val  int
    next *Node
}

func (n *Node) Val() int {
    return n.val
//         ^ defined: 12
//           ^ defined: 8
}

func params(val int, total string) string {
    return total + str.ToUpper("x")
//         ^ defined: 18
//                 ^ defined: 3
//                     ^ defined:
}

func nested() int {
    x := 1
    {
        x := 2
        _ = x
//          ^ defined: 28
    }
    return x
//         ^ defined: 26
}

func initShadow(v int) int {
    if v := v + 1; v > 0 {
//          ^ defined: 36
//                 ^ defined: 37
        return v
//             ^ defined: 37
    }
    {
        v := v + 1
//           ^ defined: 36
        return v
//             ^ defined: 44
    }
}

func collisions() int {
    var n Node
//        ^ defined: 7
    Node := 1
    _ = Node
//      ^ defined: 54
    return n.val
//         ^ defined: 52
//           ^ defined: 8
}

func bare() {
    val
//  ^ defined:
    Val
//  ^ defined:
    next
//  ^ defined:
}

func shadowImport() string {
    str := "local"
    return str
//         ^ defined: 72
}

func closure() func() int {
    count := 0
    return func() int {
        count++
//      ^ defined: 78
        return count
//             ^ defined: 78
    }
}

func literal() Node {
    return Node{val: 1}
//         ^ defined: 7
//              ^ defined: 8
}

func (total *Node) recv() int {
    return total.val
//         ^ defined: 93
//               ^ defined: 8
}



func rangeShadow(i int) int {
    for i := range i {
//                 ^ defined: 101
        _ = i
//          ^ defined: 102
    }
    return i
//         ^ defined: 101
}

func typeShadow(i any) int {
    switch i := i.(type) {
//              ^ defined: 111
    default:
        return i
//             ^ defined: 112
    }
}
