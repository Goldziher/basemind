package shapes

type Base struct {
    ID   int
    Name string
}

func (b *Base) Describe() string {
    return b.Name
//         ^ defined: 8
//           ^ defined: 5
}

type Point struct {
    Base
    X, Y int
    Next *Point
}

type Alias = Point

func (p Point) Sum() int {
    return p.X + p.Y
//         ^ defined: 22
//           ^ defined: 16
//                 ^ defined: 16
}

func (p *Point) Move(dx int) {
    p.X += dx
//  ^ defined: 29
//    ^ defined: 16
//         ^ defined: 29
    p.Next.X = dx
//    ^ defined: 17
//         ^ defined: 16
    p.Describe()
//    ^ defined: 8
    p.ID = 1
//    ^ defined: 4
    p.Base.ID = 2
//    ^ defined: 15
//         ^ defined: 4
    p.Missing()
//    ^ defined:
}

func build() {
    pt := Point{X: 1, Y: 2}
//        ^ defined: 14
//              ^ defined: 16
//                    ^ defined: 16
    pt.Move(1)
//  ^ defined: 49
//     ^ defined: 29
    pt.Sum()
//     ^ defined: 22
    q := &Point{}
//        ^ defined: 14
    q.Describe()
//  ^ defined: 58
//    ^ defined: 8
    var b Base
//        ^ defined: 3
    b.Name = ""
//  ^ defined: 63
//    ^ defined: 5
}

func viaAlias(v Alias) int {
//              ^ defined: 20
    return v.X + v.ID
//           ^ defined: 16
//                 ^ defined: 4
}
