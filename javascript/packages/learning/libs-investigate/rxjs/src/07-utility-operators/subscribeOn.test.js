import { subscribeOn } from "rxjs/operators";

const stream$ = of(1, 2, 3, 4, 5, 6, 7, 8, 9, 10);

const piped$ = stream$.pipe(
  map((index) => index * 2)
);


