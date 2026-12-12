// Golden edges: a type-only import is erased at runtime and is no runtime edge.
import type { Shape } from './shape';
import { type Size, area } from './geometry';
import type Palette from './palette';
export const compute = (shape: Shape): Size => area(shape);
//                                             ^ defined: 3
//                                                  ^ defined: 5
