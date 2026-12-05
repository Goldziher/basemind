public class Engine
{
    public int Power;
}

public class Car
{
    private Engine engine;
//           ^ defined: 1
    public Car(Engine e)
//              ^ defined: 1
    {
        this.engine = e;
//            ^ defined: 8
//                    ^ defined: 10
    }
    public Engine GetEngine()
//          ^ defined: 1
    {
        return engine;
//              ^ defined: 8
    }
    public Car Clone()
//          ^ defined: 6
    {
        return new Car(engine);
//                  ^ defined: 6
//                      ^ defined: 8
    }
}
