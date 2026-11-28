FROM mcr.microsoft.com/playwright:v1.65.1-noble

WORKDIR /opt/e2e
COPY package.json package-lock.json ./
RUN npm ci --ignore-scripts

ENV NODE_PATH=/opt/e2e/node_modules
WORKDIR /workspace/tests/e2e
CMD ["node", "/opt/e2e/node_modules/@playwright/test/cli.js", "test"]
