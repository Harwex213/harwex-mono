import { map, distinctUntilChanged, tap, switchMap, of, EMPTY } from "rxjs";
import { createStore, applyMiddleware } from "redux";
import { createEpicMiddleware } from "redux-observable";

const reducer = (state, action) => {
    if (action.type === "INCREMENT") {
        const nextState = {
            ...state,
            value: state.value + 1,
        };

        return nextState;
    }

    if (action.type === "DECREMENT") {
        const nextState = {
            ...state,
            value: state.value - 1,
        };

        return nextState;
    }
    
    if (action.type === "SET_LABEL") {
       const nextState = {
            ...state,
           label: action.label,
       };

       return nextState;
    }
    
    return state;
};

const rootEpic = (_, state$) => {
    // gate should we run some logic
    const shouldRunLogicSelector = (state) => state.value > 1;
    
    return state$.pipe(
        map(shouldRunLogicSelector),
        distinctUntilChanged(),
        tap((value) => console.log(`Root Epic: ${JSON.stringify(value)}`)),
        switchMap((value) => {
            if (!value) {
                return EMPTY;
            }
            
            const actionsToEmit = [{ type: "DECREMENT" }, { type: "SET_LABEL", label: "ameba" }];

            return of(...actionsToEmit);
        }),
    );
};

const loggerMiddleware = () => (next) => (action) => {
    console.log(`Processing ${JSON.stringify(action)}`);
    
    const result = next(action);
    
    return result;
};

const epicMiddleware = createEpicMiddleware();

const store = createStore(reducer, { value: 0, label: "none" }, applyMiddleware(loggerMiddleware, epicMiddleware));

epicMiddleware.run(rootEpic);

console.log("State", JSON.stringify(store.getState()));

store.dispatch({ type: "INCREMENT" });

console.log("State", JSON.stringify(store.getState()));

store.dispatch({ type: "INCREMENT" });

console.log("State", JSON.stringify(store.getState()));
