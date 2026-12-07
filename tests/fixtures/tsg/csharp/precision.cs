using System;
using Alias = System.Text.StringBuilder;

namespace Geometry
{
    public class Shape
    {
        public int Size;
        protected int Inherited;

        public int Area() { return Size; }
//                                 ^ defined: 8
    }

    public class Square : Shape
    {
        private int side;

        public int Side { get { return side; } }
//                                     ^ defined: 17

        public Square(int side)
        {
            this.side = side;
//               ^ defined: 17
//                      ^ defined: 22
        }

        public int Grow(int size)
        {
            int local = size;
//                      ^ defined: 29
            {
                int inner = local;
//                          ^ defined: 31
            }
            return inner;
//                 ^ defined:
        }

        public int Bare()
        {
            _ = Size;
//              ^ defined: 8
            _ = Area;
//              ^ defined: 11
            return Inherited;
//                 ^ defined: 9
        }

        public void Names(int Square)
        {
            Square = 1;
//          ^ defined: 51
            Shape s = null;
//          ^ defined: 6
        }

        public void Lambdas()
        {
            Func<int, int> f = side => side + 1;
//                                     ^ defined: 61
            foreach (var item in new int[0]) {
                Console.WriteLine(item);
//                                ^ defined: 63
            }
            Console.WriteLine(item);
//                            ^ defined:
            try { } catch (Exception ex) {
                Console.WriteLine(ex);
//                                ^ defined: 69
            }
            Console.WriteLine(ex);
//                            ^ defined:
            Alias b = null;
//          ^ defined: 2
        }
    }
}
