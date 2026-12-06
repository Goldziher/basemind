<?php

namespace Geometry;

use Geometry\Shapes\Shape;
use Geometry\Shapes\Base as BaseAlias;
use function strlen;

interface Shape
{
    public function area(): float;
}

trait Named
{
    public function name(): string
    {
        return 'named';
    }
}

abstract class Base
{
    protected int $id;
}

class Circle extends Base implements Shape
{
    use Named;

    private float $radius;

    public function __construct(float $radius)
    {
        $this->radius = $radius;
    }

    public function area(): float
    {
        return M_PI * $this->radius * $this->radius;
    }

    public function scaled(float $factor): Circle
    {
        return new Circle($this->radius * $factor);
    }

    public function total(Shape $other): float
    {
        return $this->area() + $other->area();
    }
}

function make(float $radius): Shape
{
    return new Circle($radius);
}
