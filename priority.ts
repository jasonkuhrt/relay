import type {TaskScheduler} from 'relay-runtime';
declare const scheduler: TaskScheduler;
scheduler.schedule(() => {});
scheduler.schedule(() => {}, 'default');
scheduler.schedule(() => {}, 'low');
// @ts-expect-error Unknown priority
scheduler.schedule(() => {}, 'urgent');
