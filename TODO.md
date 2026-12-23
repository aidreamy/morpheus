# Servidor e Stations

- [x] Definir configuração compartilhada, identidade da Station e índice local de referências remotas.
- [x] Criar o host headless com operações de sessão e turno, reutilizando montagem, execução, contexto e persistência existentes.
- [x] Expor o mesmo contrato em STDIO e em HTTPS com SSE.
- [x] Validar autenticação, cancelamento, retomada, limites e erros.
- [x] Integrar listagem, seleção e recuperação de sessões na TUI e GUI. Usar os blocos fixos para falhas de comunicação.
- [x] Expor Stations nas configurações da TUI e GUI e no comando `/station`.
- [x] Integrar o WhatsApp à execução da Station, preservando autorização e entrega.
- [x] Validar compatibilidade, recuperação e isolamento de sessões. Registrar as verificações e eventuais bloqueios.
- [x] Revisar o reaproveitamento dos seletores de `/station` e a lógica compartilhada entre interfaces e transportes.

## Verificação

- Biblioteca, 1.242 testes passaram e 6 ficaram ignorados. TUI, 1.340 passaram e 22 ficaram ignorados. A revisão incluiu a seleção de uma Station pelo ID filtrado no seletor da TUI e a propagação de uma recusa explícita do servidor sem repetir o pedido.
- A checagem da GUI com a feature `gui` incluiu a compilação dos testes e dos binários.
- O teste de limite de frames no leitor SSE compartilhado e os cinco testes existentes do cliente HTTP do OpenCode passaram.
- Os casos de catálogo da TUI ganharam a linha Stations nas listas esperadas. A verificação da ordem e das linhas existentes permaneceu igual. O fixture do WhatsApp declara o valor padrão da configuração da Station.
- O teste de integração com provedor simulado foi repetido após a revisão e passou por STDIO e por HTTPS/SSE atrás de um proxy TLS de teste. Cobriu autenticação, limites de requisição, isolamento do índice, cancelamento, retomada por cursor e continuação com o contexto recuperado após reinício.
- A suíte concorrente revelou uma corrida na liberação do lock do workflow quando outro processo herdava o descritor durante um fork. O código agora libera o lock no fim do objeto. As asserções existentes foram preservadas.
- A cobertura remota desta entrega é a execução nativa em Build, Ask e Yolo. O servidor usa um workspace provisionado por Station. Os recursos locais existentes continuam disponíveis nas sessões locais.

## Garantias

- Cada sessão tem uma Station imutável e uma única fonte de verdade. Identificadores persistem após renomear ou alterar o endereço.
- O cliente mantém só referências e metadados para sessões remotas. Uma falha de recuperação explica sua causa e não cria uma sessão local.
- Local e remoto podem executar em paralelo. Cada turno roda integralmente no host da sessão.
- A rede usa HTTPS e SSE. STDIO usa apenas os streams do processo. Os adaptadores chamam o mesmo serviço e o ciclo de execução não depende da conexão do cliente remoto.
- Entrada antiga em `setup.json` e sessões locais existentes continuam legíveis. A configuração por ENV segue a precedência do mecanismo existente e não grava credenciais no índice.
- Preservar cancelamento, contexto e permissões. O WhatsApp conserva o controle de acesso de chats. Usar os blocos fixos de erro existentes e indicadores de atividade no componente responsável.
- `/station` usa o seletor pesquisável existente em cada interface, incluindo navegação, confirmação e descarte pelo teclado e pelo mouse.
- Testes existentes devem continuar passando com sua lógica de validação preservada. Ajustes de teste se limitam às mudanças arquiteturais necessárias. Usar os limites de Cargo definidos no repositório.
- A API confirma o início após gravar o turno. O fechamento da conexão de uma interface remota não encerra o trabalho. Uma reinicialização recupera o histórico gravado e sinaliza a interrupção.
- O cliente verifica identidade e versão da Station. Respostas interativas carregam a identidade do pedido e são aceitas uma vez. O cursor de SSE permite retomar eventos recentes e recuperar um snapshot quando a janela é insuficiente.
