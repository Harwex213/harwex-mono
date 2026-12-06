const hasPathSet = (value: string | undefined): value is string => {
  return value !== undefined && value.length > 0;
};

export { hasPathSet };
