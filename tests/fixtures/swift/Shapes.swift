import Foundation

protocol Shape {
    func area() -> Double
}

class Base {
    let id: Int

    init(id: Int) {
        self.id = id
    }
}

class Circle: Base, Shape {
    let radius: Double

    init(radius: Double) {
        self.radius = radius
        super.init(id: 0)
    }

    func area() -> Double {
        return Double.pi * radius * radius
    }

    func scaled(factor: Double) -> Circle {
        return Circle(radius: radius * factor)
    }
}

func make(radius: Double) -> Shape {
    return Circle(radius: radius)
}
