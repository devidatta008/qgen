# Chemical Thermodynamics and Reaction Equilibria

## 1. First Law of Thermodynamics and Enthalpy

The internal energy $U$ of a closed thermodynamic system is a state function whose change depends only on the initial and final states, regardless of the path taken. Under the IUPAC sign convention, heat $q$ absorbed by the system and work $w$ done on the system are positive:

$$\Delta U = q + w$$

For expansion or compression against a constant external pressure $P_{\text{ext}}$, pressure-volume work is given by $w = -P_{\text{ext}}\Delta V$. Consequently, during a free expansion into a vacuum ($P_{\text{ext}} = 0$), $w = 0$ even though $\Delta V > 0$.

For an ideal gas, internal energy depends solely on absolute temperature $T$. Therefore, during any isothermal process ($\Delta T = 0$) involving an ideal gas, $\Delta U = 0$ and $q = -w$. However, for a real gas experiencing intermolecular attractions, $\Delta U \neq 0$ during isothermal expansion because potential energy changes with intermolecular separation.

At constant pressure with only $P$–$V$ work, heat transfer equals the enthalpy change $\Delta H = \Delta U + \Delta(PV)$. For reactions involving ideal gases at constant temperature:

$$\Delta H = \Delta U + \Delta n_g R T$$

where $\Delta n_g = n_{\text{gas, products}} - n_{\text{gas, reactants}}$ and $R = 8.314\text{ J mol}^{-1}\text{ K}^{-1}$. Students commonly err by including solid or liquid stoichiometric coefficients in $\Delta n_g$ or failing to convert $\Delta U$ from $\text{kJ}$ to $\text{J}$ when adding $\Delta n_g R T$.

## 2. Entropy, Gibbs Free Energy, and Spontaneity

The Second Law requires that the total entropy of an isolated system (system plus surroundings) never decreases for a spontaneous process: $\Delta S_{\text{univ}} = \Delta S_{\text{sys}} + \Delta S_{\text{surr}} > 0$. At constant temperature $T$ and pressure $P$, spontaneity is governed exclusively by the Gibbs free energy change:

$$\Delta G = \Delta H - T \Delta S$$

A process at constant $T$ and $P$ is spontaneous when $\Delta G < 0$, at equilibrium when $\Delta G = 0$, and non-spontaneous in the forward direction when $\Delta G > 0$. Note a crucial boundary condition: $\Delta G < 0$ predicts **thermodynamic favorability**, not **reaction rate**; a kinetically hindered reaction (high activation energy) can have $\Delta G^\circ \ll 0$ yet proceed immeasurably slowly at $298\text{ K}$.

Table 1: Standard Thermodynamic Properties at 298.15 K (1 bar)

| Species | State | $\Delta H_f^\circ$ (kJ/mol) | $S^\circ$ (J/mol K) | $\Delta G_f^\circ$ (kJ/mol) |
| --- | --- | --- | --- | --- |
| $\text{N}_2$ | g | 0.0 | 191.6 | 0.0 |
| $\text{H}_2$ | g | 0.0 | 130.7 | 0.0 |
| $\text{NH}_3$ | g | -45.9 | 192.8 | -16.4 |
| $\text{CO}_2$ | g | -393.5 | 213.8 | -394.4 |
| $\text{H}_2\text{O}$ | l | -285.8 | 70.0 | -237.1 |
| $\text{H}_2\text{O}$ | g | -241.8 | 188.8 | -228.6 |

## 3. Chemical Equilibrium and the van 't Hoff Relation

Under non-standard conditions, the reaction Gibbs energy depends on the reaction quotient $Q$:

$$\Delta G = \Delta G^\circ + R T \ln Q$$

At chemical equilibrium, $\Delta G = 0$ and $Q = K$, yielding the fundamental equilibrium relation:

$$\Delta G^\circ = -R T \ln K$$

When a reaction is exothermic ($\Delta H^\circ < 0$), increasing temperature decreases the equilibrium constant $K$, whereas for an endothermic reaction ($\Delta H^\circ > 0$), raising temperature increases $K$. Assuming $\Delta H^\circ$ is constant over a narrow temperature range, the van 't Hoff equation relates $K_1$ at $T_1$ to $K_2$ at $T_2$:

$$\ln \left(\frac{K_2}{K_1}\right) = -\frac{\Delta H^\circ}{R} \left(\frac{1}{T_2} - \frac{1}{T_1}\right)$$

Adding an inert gas at **constant volume** increases total pressure, yet leaves the partial pressures of all reacting gases unchanged, so the equilibrium position does not shift. Conversely, adding an inert gas at **constant total pressure** expands the volume, lowering partial pressures and shifting equilibrium toward the side with more moles of gas ($\Delta n_g > 0$).

Table 2: Equilibrium Constants for Ammonia Synthesis ($\text{N}_2 + 3\text{H}_2 \rightleftharpoons 2\text{NH}_3$)

| Temperature (K) | $K_p$ ($\text{bar}^{-2}$) | $\Delta H^\circ$ (kJ/mol) | $\Delta S^\circ$ (J/mol K) |
| --- | --- | --- | --- |
| 300 | 6.8e5 | -92.2 | -198.8 |
| 500 | 3.6e-2 | -98.5 | -214.0 |
| 700 | 7.9e-5 | -102.1 | -220.4 |
| 900 | 2.1e-6 | -104.3 | -223.2 |
