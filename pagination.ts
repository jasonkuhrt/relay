import {usePrefetchableForwardPaginationFragment} from 'react-relay';
import type {GraphQLTaggedNode, FragmentRefs} from 'relay-runtime';

type Friends = Readonly<{name: string}>;
type FriendsKey = Readonly<{
  ' $data'?: Friends;
  ' $fragmentSpreads': FragmentRefs<'Friends_user'>;
}>;
declare const fragment: GraphQLTaggedNode;
declare const user: FriendsKey;
declare const maybeUser: FriendsKey | null | undefined;

const full = usePrefetchableForwardPaginationFragment(
  fragment, user, 10, 20, undefined, 1, false, 200,
);
const optional = usePrefetchableForwardPaginationFragment(
  fragment, maybeUser, 10, 20, undefined, 1, false, 200,
);
const name: string = full.data.name;
const optionalName: string | undefined = optional.data?.name;
// @ts-expect-error A nullable reference must still require a data check.
const unchecked: string = optional.data.name;
usePrefetchableForwardPaginationFragment(fragment, user, 10);
usePrefetchableForwardPaginationFragment(fragment, user, 10, 20, undefined, 1, false, null);
usePrefetchableForwardPaginationFragment(fragment, maybeUser, 10, 20, undefined, 1, false, undefined);
// @ts-expect-error A cap cannot be a string.
usePrefetchableForwardPaginationFragment(fragment, user, 10, 20, undefined, 1, false, '200');
