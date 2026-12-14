namespace Alpha.Beta.Gamma.Delta.Epsilon.Zeta.Eta
{
    public class Cell
    {
        public static void Make() { }
    }
}

class App
{
    void Run()
    {
        Alpha.Beta.Gamma.Delta.Epsilon.Zeta.Eta.Cell.Make();
//      ^ defined: 1
//            ^ defined: 1
//                 ^ defined: 1
//                       ^ defined: 1
//                             ^ defined: 1
//                                     ^ defined: 1
//                                          ^ defined: 1
//                                              ^ defined: 3
//                                                   ^ defined: 5
    }
}
