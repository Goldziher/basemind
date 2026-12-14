namespace Alpha.Beta.Gamma.Delta.Epsilon.Zeta;

public class Cell
{
    public static void Make() { }
}

class App
{
    void Run()
    {
        Alpha.Beta.Gamma.Delta.Epsilon.Zeta.Cell.Make();
//      ^ defined: 1
//            ^ defined: 1
//                 ^ defined: 1
//                       ^ defined: 1
//                             ^ defined: 1
//                                     ^ defined: 1
//                                          ^ defined: 3
//                                               ^ defined: 5
    }
}
