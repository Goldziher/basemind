public class Animal
{
    public string Name;
    public void Speak() { }
}

public interface IShape
{
    double Area();
}

public class Dog : Animal
//                  ^ defined: 1
{
    public void Fetch()
    {
        Speak();
//       ^ defined: 4
        this.Speak();
//            ^ defined: 4
        Name = "dog";
//       ^ defined: 3
    }
}

public class Square : Animal, IShape
//                     ^ defined: 1
//                             ^ defined: 7
{
    public double Area() { return 0; }
}

public class Puppy : Dog
{
    public void Play()
    {
        Speak();
//       ^ defined: 4
    }
}
